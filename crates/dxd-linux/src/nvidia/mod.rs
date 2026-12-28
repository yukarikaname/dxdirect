//! NVIDIA vendor module.
//!
//! The native path speaks the open kernel modules' RM ioctl ABI directly
//! through [`rm::RmSession`]: open `/dev/nvidiactl` + `/dev/nvidiaN`,
//! verify the card identity, allocate the client/device/subdevice handle
//! chain, allocate system memory and map it for CPU access. Execution
//! (UVM GPU virtual addresses, channels, QMD submission) is the next
//! increment; the constants and protocol facts proven by the M1L work are
//! recorded in [`m1l`].

pub mod channel;
pub mod m1l;
pub mod push;
pub mod rm;
pub mod uvm;

use super::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError, VendorKind,
    page_align_up,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Caller-chosen RM handles for the identity chain (the client handle is
/// assigned by RM; device/subdevice/vaspace/memory handles are caller picks).
const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;
const H_VASPACE: u32 = 0x12;
const FIRST_MEMORY_HANDLE: u32 = 0x13;

/// Caller-chosen RM handles for the channel object chain.
const H_USERMODE: u32 = 0x15;
const H_TSG: u32 = 0x16;
const H_CONTEXT: u32 = 0x17;
const H_CHANNEL: u32 = 0x18;
const H_COMPUTE: u32 = 0x19;

/// Arena placement: the ring sits at offset 0 (8-entry GPFIFO = 64
/// bytes), the 512-byte USERD at 512, the pushbuffer at 2048 and the
/// completion semaphore slot at 3072.
const ARENA_RING_OFFSET: u64 = 0;
const ARENA_USERD_OFFSET: u64 = 512;
const ARENA_PUSH_OFFSET: u64 = 2048;
const ARENA_COMPLETION_OFFSET: u64 = 3072;
const ARENA_SIZE: u64 = 4096;

/// Completion wait polling cadence: sparse (1 ms), never a busy poll of
/// the UVM-mapped signal slot.
const COMPLETION_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Context-region alignment: the proven profile rounds the reported
/// `totalBufferSize` up to a multiple of 2 MiB.
const CTX_REGION_ALIGN: u64 = 2 * 1024 * 1024;

/// GPU virtual address allocations start at a 2 MiB aligned slot.
const GPU_VA_ALIGN: u64 = 1 << 21;

/// CPU mapping address space for this process. Fixed-address reservations
/// are placed from here upward, one 2 MiB slot per allocation.
const MAP_BASE_START: u64 = 0x400_0000_0000;
const MAP_BASE_STEP: u64 = 1 << 21;
/// Each device instance owns one 1 GiB region of the mapping address
/// space, so several devices (or test threads) in one process never
/// contend for the same fixed addresses.
const MAP_REGION_SIZE: u64 = 1 << 30;
const MAP_REGIONS: u64 = 64;
const MAP_RESERVE_ATTEMPTS: u32 = 64;

static NEXT_MAP_REGION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct CpuMapping {
    /// Fixed CPU mapping base (the reservation slot).
    base: u64,
    /// Per-mapping descriptor opened for NVOS33 + fixed mmap.
    fd: i32,
    /// Linear address RM reported for the mapping; NVOS34 acknowledges it.
    rm_address: u64,
}

struct Allocation {
    /// Size RM actually allocated (page aligned, may exceed the request).
    size: u64,
    /// Fixed CPU mapping when mapped through this session.
    mapping: Option<CpuMapping>,
    /// GPU virtual address when mapped through UVM (external range).
    gpu_va: Option<u64>,
}

/// A brought-up GPFIFO channel: the object handles, the USERMODE mapping
/// (doorbell), the arena allocation carrying the ring + USERD, the UVM
/// context region and the work submit token.
#[derive(Clone, Copy, Debug)]
pub struct ChannelBinding {
    pub h_usermode: u32,
    pub h_tsg: u32,
    pub h_context: u32,
    pub h_channel: u32,
    pub h_compute: u32,
    /// Fixed CPU base of the 64 KiB USERMODE mapping.
    pub usermode_base: u64,
    /// Per-mapping descriptor of the USERMODE mapping.
    pub usermode_fd: i32,
    /// Linear address RM reported for the USERMODE mapping.
    pub usermode_rm_address: u64,
    /// Doorbell address (`usermode_base + NVC361_NOTIFY_CHANNEL_PENDING`).
    pub doorbell: u64,
    /// RM memory handle of the arena allocation (ring + USERD + push +
    /// completion slot).
    pub arena_handle: u32,
    /// Fixed CPU base of the persistent arena mapping.
    pub arena_cpu_base: u64,
    /// GPU virtual address of the arena allocation.
    pub arena_gpu_va: u64,
    /// GPU virtual address of the first GPFIFO ring entry.
    pub ring_gpu_va: u64,
    /// UVM-registered context region.
    pub region_base: u64,
    pub region_length: u64,
    /// Work submit token RM assigned to the channel.
    pub token: u32,
}

/// Native NVIDIA device over one RM session.
pub struct NvidiaM1l {
    device_name: String,
    session: rm::RmSession,
    allocations: HashMap<u32, Allocation>,
    next_memory_handle: u32,
    next_map_base: u64,
    map_base_limit: u64,
    /// GPU VA bump pointer and exclusive upper bound (both 0 when UVM is
    /// not registered on the session).
    next_gpu_va: u64,
    gpu_va_limit: u64,
    /// The live channel, when [`Self::bring_up_channel`] succeeded.
    channel: Option<ChannelBinding>,
    /// Signal value of the in-flight semaphore release, while it has not
    /// completed (or been observed completed).
    in_flight: Option<u32>,
    /// Number of published flights; the USERD `GPPut` counter (entry
    /// units) advances with each publication.
    put_count: u32,
    /// Set when a completion wait timed out: the GPU may still be
    /// running, so no further submission is allowed on this channel.
    wedged: bool,
}

impl NvidiaM1l {
    /// Open the NVIDIA path for `device_name` (a render node like
    /// `/dev/dri/renderD128` or a `/dev/nvidiaN` node). Resolves the PCI
    /// identity of the node, opens the matching `/dev/nvidiaN` card,
    /// verifies it through RM card info, and allocates the device and
    /// subdevice handles.
    pub fn open(device_name: &str) -> Result<Self> {
        let mut session = open_card(device_name)?;
        session
            .alloc_device(H_DEVICE, 0, false)
            .map_err(|e| rm_error("alloc device", e))?;
        session
            .alloc_subdevice(H_SUBDEVICE, 0)
            .map_err(|e| rm_error("alloc subdevice", e))?;
        session.init_uvm().map_err(|e| rm_error("init uvm", e))?;
        session
            .register_gpu()
            .map_err(|e| rm_error("register gpu", e))?;
        session
            .alloc_vaspace(H_VASPACE)
            .map_err(|e| rm_error("alloc vaspace", e))?;
        session
            .register_vaspace()
            .map_err(|e| rm_error("register vaspace", e))?;
        let card = session.card();
        let name = format!(
            "NVIDIA {:04x}:{:04x} at {:04x}:{:02x}:{:02x}.{}",
            card.vendor_id, card.device_id, card.domain, card.bus, card.slot, card.function
        );
        let _ = device_name;
        Ok(Self::from_session_with_name(session, name))
    }

    /// Build a device over an already opened [`rm::RmSession`] (the
    /// session must already own the device + subdevice handles). Used by
    /// the offline tests with a scripted transport.
    pub fn from_session(session: rm::RmSession) -> Self {
        let card = session.card();
        let name = format!(
            "NVIDIA {:04x}:{:04x} at {:04x}:{:02x}:{:02x}.{}",
            card.vendor_id, card.device_id, card.domain, card.bus, card.slot, card.function
        );
        Self::from_session_with_name(session, name)
    }

    fn from_session_with_name(session: rm::RmSession, device_name: String) -> Self {
        let region = NEXT_MAP_REGION.fetch_add(1, Ordering::Relaxed) % MAP_REGIONS;
        let map_base_start = MAP_BASE_START + region * MAP_REGION_SIZE;
        let (next_gpu_va, gpu_va_limit) = match session.va_space() {
            Some((base, limit)) => {
                let align = GPU_VA_ALIGN - 1;
                let start = base
                    .max(rm::PAGE)
                    .checked_add(align)
                    .map(|v| v & !align)
                    .unwrap_or(0);
                (start, limit)
            }
            None => (0, 0),
        };
        Self {
            device_name,
            session,
            allocations: HashMap::new(),
            next_memory_handle: FIRST_MEMORY_HANDLE,
            next_map_base: map_base_start,
            map_base_limit: map_base_start + MAP_REGION_SIZE,
            next_gpu_va,
            gpu_va_limit,
            channel: None,
            in_flight: None,
            put_count: 0,
            wedged: false,
        }
    }

    fn uvm_enabled(&self) -> bool {
        self.gpu_va_limit != 0
    }

    /// The M1L knowledge bundle (constants + protocol record).
    pub fn knowledge(&self) -> &'static str {
        m1l::PROVEN_RUNTIME
    }

    /// The identity reported by the RM card info ioctl.
    pub fn card(&self) -> rm::CardId {
        self.session.card()
    }

    fn next_handle(&mut self) -> u32 {
        loop {
            let h = self.next_memory_handle;
            self.next_memory_handle = h.wrapping_add(1);
            if h == 0
                || h == H_DEVICE
                || h == H_SUBDEVICE
                || h == H_VASPACE
                || h == H_USERMODE
                || h == H_TSG
                || h == H_CONTEXT
                || h == H_CHANNEL
                || h == H_COMPUTE
                || h == self.session.client_handle()
            {
                continue;
            }
            return h;
        }
    }

    fn allocation_len(&self, handle: u64) -> Result<(u32, u64)> {
        let h = u32::try_from(handle)
            .map_err(|_| VendorError::Internal("allocation handle out of range"))?;
        let alloc = self
            .allocations
            .get(&h)
            .ok_or(VendorError::Internal("unknown NVIDIA allocation handle"))?;
        Ok((h, alloc.size))
    }

    /// Reserve a fixed address range for `len` bytes, advancing the
    /// mapping bump pointer until the kernel accepts a reservation.
    fn reserve_any(&mut self, len: u64) -> Result<u64> {
        let step = len.div_ceil(MAP_BASE_STEP) * MAP_BASE_STEP;
        for _ in 0..MAP_RESERVE_ATTEMPTS {
            let base = self.next_map_base;
            let next = base
                .checked_add(step)
                .ok_or(VendorError::Internal("CPU mapping address space overflow"))?;
            if next > self.map_base_limit {
                return Err(VendorError::Internal("CPU mapping address space exhausted"));
            }
            self.next_map_base = next;
            match self.session.reserve(base, len) {
                Ok(()) => return Ok(base),
                // Address already taken: try the next slot.
                Err(rm::RmError::Io { .. }) => continue,
                Err(e) => return Err(rm_error("reserve mapping", e)),
            }
        }
        Err(VendorError::Internal(
            "no free CPU mapping address slot found",
        ))
    }

    /// Map `h` (with `len` bytes) at a fresh fixed base, then publish the
    /// pointer on `mem` when it belongs to this allocation.
    fn map_handle(&mut self, h: u32, len: u64, mem: Option<&mut GpuMem>) -> Result<u64> {
        let base = self.reserve_any(len)?;
        let mapped = match self.session.map_cpu(H_DEVICE, h, base, len) {
            Ok(mapped) => mapped,
            Err(e) => {
                // The reservation is still ours; give it back if the
                // session is still healthy (it refuses calls once poisoned).
                let _ = self.session.release(base, len);
                return Err(rm_error("map memory", e));
            }
        };
        if let Some(alloc) = self.allocations.get_mut(&h) {
            alloc.mapping = Some(CpuMapping {
                base,
                fd: mapped.fd,
                rm_address: mapped.address,
            });
        }
        if let Some(mem) = mem {
            mem.cpu_ptr = Some(base as *mut u8);
        }
        Ok(base)
    }

    fn unmap_handle(&mut self, h: u32, len: u64, mem: Option<&mut GpuMem>) -> Result<()> {
        let mapping = self
            .allocations
            .get(&h)
            .and_then(|alloc| alloc.mapping)
            .ok_or(VendorError::Internal("allocation is not CPU-mapped"))?;
        // Teardown order follows the proven mapping protocol: drop the
        // CPU VMA first, then let RM acknowledge the unmap, then close
        // the per-mapping descriptor (inside unmap_cpu).
        if let Err(e) = self.session.release(mapping.base, len) {
            return Err(rm_error("release mapping", e));
        }
        if let Some(alloc) = self.allocations.get_mut(&h) {
            alloc.mapping = None;
        }
        if let Some(mem) = mem {
            mem.cpu_ptr = None;
        }
        self.session
            .unmap_cpu(H_DEVICE, h, mapping.rm_address, mapping.fd)
            .map_err(|e| rm_error("unmap memory", e))
    }

    /// Run `f` with a CPU pointer covering the whole allocation, mapping
    /// the allocation temporarily when it is not already mapped.
    fn with_cpu_mapping<R>(
        &mut self,
        mem: &mut GpuMem,
        f: impl FnOnce(*mut u8, usize) -> R,
    ) -> Result<R> {
        let (h, len) = self.allocation_len(mem.handle)?;
        let existing = self.allocations.get(&h).and_then(|alloc| alloc.mapping);
        let base = match existing {
            Some(mapping) => mapping.base,
            None => {
                let base = self.reserve_any(len)?;
                let mapped = match self.session.map_cpu(H_DEVICE, h, base, len) {
                    Ok(mapped) => mapped,
                    Err(e) => {
                        let _ = self.session.release(base, len);
                        return Err(rm_error("map memory", e));
                    }
                };
                if let Some(alloc) = self.allocations.get_mut(&h) {
                    alloc.mapping = Some(CpuMapping {
                        base,
                        fd: mapped.fd,
                        rm_address: mapped.address,
                    });
                }
                base
            }
        };
        mem.cpu_ptr = Some(base as *mut u8);
        mem.size = len;
        let result = f(base as *mut u8, len as usize);
        if existing.is_none() {
            self.unmap_handle(h, len, Some(mem))?;
        }
        Ok(result)
    }

    /// Reserve a GPU VA span from the bump allocator without binding an
    /// RM memory object to it. Used for the channel context region, which
    /// UVM maps directly from the registered window.
    fn reserve_gpu_span(&mut self, len: u64) -> Result<u64> {
        if !self.uvm_enabled() {
            return Err(VendorError::Internal(
                "UVM is not registered on this session",
            ));
        }
        if len == 0 || len % GPU_VA_ALIGN != 0 {
            return Err(VendorError::InvalidArgument(
                "GPU VA span must be a non-zero multiple of the VA alignment",
            ));
        }
        // The span base must itself be VA-aligned: the bump pointer can
        // sit mid-slot after small allocations (the proven profile places
        // the context region on an aligned boundary).
        let align = GPU_VA_ALIGN - 1;
        let base = self
            .next_gpu_va
            .checked_add(align)
            .map(|v| v & !align)
            .ok_or(VendorError::Internal(
                "GPU virtual address space overflow",
            ))?;
        let end = base
            .checked_add(len)
            .ok_or(VendorError::Internal(
                "GPU virtual address space overflow",
            ))?;
        if self.next_gpu_va == 0 || end > self.gpu_va_limit {
            return Err(VendorError::Internal(
                "GPU virtual address space exhausted",
            ));
        }
        self.next_gpu_va = end;
        Ok(base)
    }

    /// Bring up one GPFIFO channel with the proven M1L profile: USERMODE
    /// object + CPU mapping (doorbell / USERD), TSG + context share under
    /// the VASpace, arena allocation (ring + USERD), the channel itself,
    /// the compute GR object, the UVM context region sized by
    /// `GET_CTX_BUFFER_SIZE`, and finally the work submit token plus
    /// `GPFIFO_SCHEDULE { bEnable: 1 }`.
    ///
    /// No GPU engine work is published; this only prepares the channel.
    pub fn bring_up_channel(&mut self) -> Result<ChannelBinding> {
        if self.channel.is_some() {
            return Err(VendorError::Internal("channel is already brought up"));
        }
        if !self.uvm_enabled() {
            return Err(VendorError::Internal(
                "channel bring-up requires UVM GPU virtual addresses",
            ));
        }
        // A fresh channel starts with a fresh USERD and submission state.
        self.in_flight = None;
        self.put_count = 0;
        self.wedged = false;
        let client = self.session.client_handle();
        let mut scratch = ChannelScratch::default();

        // 1. USERMODE object + fixed CPU mapping.
        self.session
            .alloc_usermode(H_USERMODE)
            .map_err(|e| rm_error("alloc usermode", e))?;
        let usermode_base = match self.reserve_any(channel::NV_USERMODE_SIZE) {
            Ok(base) => base,
            Err(e) => {
                let _ = self.session.free_object(client, H_SUBDEVICE, H_USERMODE);
                return Err(e);
            }
        };
        scratch.usermode_base = usermode_base;
        match self
            .session
            .map_cpu_dev(H_DEVICE, H_USERMODE, usermode_base, channel::NV_USERMODE_SIZE)
        {
            Ok(mapped) => scratch.usermode_mapped = Some(mapped),
            Err(e) => {
                let _ = self.session.release(usermode_base, channel::NV_USERMODE_SIZE);
                let _ = self.session.free_object(client, H_SUBDEVICE, H_USERMODE);
                return Err(rm_error("map usermode", e));
            }
        }
        // The driver zeroes USERD on creation; refuse to continue on a
        // dirty mapping (publication would otherwise resume stale work).
        // SAFETY: `usermode_base` covers the freshly mapped USERMODE.
        let userd = unsafe { &*(usermode_base as *const channel::Nvc56fControl) };
        if userd.gp_get != 0 || userd.gp_put != 0 {
            self.abort_channel_bringup(scratch);
            return Err(VendorError::Internal(
                "USERMODE mapping is not empty after creation",
            ));
        }

        // 2. TSG + context share under the VASpace.
        if let Err(e) = self.session.alloc_tsg(H_TSG, H_VASPACE) {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("alloc tsg", e));
        }
        scratch.tsg_allocated = true;
        if let Err(e) = self.session.alloc_context_share(H_CONTEXT, H_TSG, H_VASPACE) {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("alloc context share", e));
        }
        scratch.context_allocated = true;

        // 3. Arena allocation: RM memory + UVM GPU VA (ring + USERD).
        let arena = match self.alloc_gpu(ARENA_SIZE) {
            Ok(arena) => arena,
            Err(e) => {
                self.abort_channel_bringup(scratch);
                return Err(e);
            }
        };
        // GpuMem is Copy: the scratch keeps a copy for rollback while
        // the local stays owned for the ring config and the binding.
        scratch.arena = Some(arena);

        // The arena stays CPU-mapped for the channel's lifetime: the
        // submission spine writes the pushbuffer, ring entry and GPPut
        // through this mapping and observes the completion slot through
        // it (the reference's own reader path, never a separate one).
        let arena_h = u32::try_from(arena.handle)
            .map_err(|_| VendorError::Internal("arena handle out of range"))?;
        let arena_cpu_base = match self.map_handle(arena_h, ARENA_SIZE, None) {
            Ok(base) => base,
            Err(e) => {
                self.abort_channel_bringup(scratch);
                return Err(e);
            }
        };

        // 4. Channel under the TSG.
        let ring = channel::ChannelRingConfig {
            gp_fifo_offset: arena
                .gpu_va
                .checked_add(ARENA_RING_OFFSET)
                .ok_or(VendorError::Internal("GPU virtual address overflow"))?,
            h_userd_memory: u32::try_from(arena.handle)
                .map_err(|_| VendorError::Internal("arena handle out of range"))?,
            userd_offset: ARENA_USERD_OFFSET,
            slot: 0,
        };
        if let Err(e) = self.session.alloc_channel(H_CHANNEL, H_TSG, H_CONTEXT, ring) {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("alloc channel", e));
        }
        scratch.channel_allocated = true;

        // 5. Compute GR object under the channel.
        if let Err(e) = self
            .session
            .alloc_compute(H_COMPUTE, H_CHANNEL, m1l::GB206_COMPUTE_CLASS)
        {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("alloc compute", e));
        }

        // 6. Context region: size probe, 2 MiB rounding, UVM registration.
        let total = match self.session.get_ctx_buffer_size(H_CHANNEL) {
            Ok(total) => total,
            Err(e) => {
                self.abort_channel_bringup(scratch);
                return Err(rm_error("get ctx buffer size", e));
            }
        };
        if total == 0 {
            self.abort_channel_bringup(scratch);
            return Err(VendorError::Internal(
                "RM reported a zero context buffer size",
            ));
        }
        let region_length = total.div_ceil(CTX_REGION_ALIGN) * CTX_REGION_ALIGN;
        let region_base = match self.reserve_gpu_span(region_length) {
            Ok(base) => base,
            Err(e) => {
                self.abort_channel_bringup(scratch);
                return Err(e);
            }
        };
        if let Err(e) = self.session.register_channel(region_base, region_length, H_CHANNEL) {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("uvm register channel", e));
        }
        scratch.region_registered = true;

        // 7. Work submit token + scheduling enable.
        let token = match self.session.get_work_submit_token(H_CHANNEL) {
            Ok(token) => token,
            Err(e) => {
                self.abort_channel_bringup(scratch);
                return Err(rm_error("get work submit token", e));
            }
        };
        if let Err(e) = self.session.gpfifo_schedule(H_CHANNEL, true) {
            self.abort_channel_bringup(scratch);
            return Err(rm_error("gpfifo schedule", e));
        }

        let usermode = scratch.usermode_mapped.expect("usermode mapped above");
        let binding = ChannelBinding {
            h_usermode: H_USERMODE,
            h_tsg: H_TSG,
            h_context: H_CONTEXT,
            h_channel: H_CHANNEL,
            h_compute: H_COMPUTE,
            usermode_base,
            usermode_fd: usermode.fd,
            usermode_rm_address: usermode.address,
            doorbell: usermode_base + channel::NOTIFY_CHANNEL_PENDING_OFFSET,
            arena_handle: u32::try_from(arena.handle)
                .map_err(|_| VendorError::Internal("arena handle out of range"))?,
            arena_cpu_base,
            arena_gpu_va: arena.gpu_va,
            ring_gpu_va: ring.gp_fifo_offset,
            region_base,
            region_length,
            token,
        };
        self.channel = Some(binding);
        Ok(binding)
    }

    /// Publish the F1k submission smoke workload on the live channel: a
    /// host-only semaphore-release pushbuffer (MEMBAR barrier, L2->sysmem
    /// invalidate, 32-bit semaphore `RELEASE` with WFI) at the arena push
    /// slot, a GPFIFO ring entry pointing at it, `GPPut` (entry units,
    /// monotonic) and finally the doorbell write with the work submit
    /// token.
    ///
    /// Publication order follows the proven profile: pushbuffer bytes and
    /// ring entry in memory first, fence, `GPPut`, fence, doorbell. The
    /// GPU writes `signal` into the arena completion slot when the flight
    /// retires; observe it with [`Self::wait_completion`]. No shader
    /// engine is touched, so this cannot corrupt GPU state.
    pub fn publish_semaphore_release(&mut self, signal: u32) -> Result<()> {
        let binding = *self
            .channel
            .as_ref()
            .ok_or(VendorError::Internal("no channel to submit on"))?;
        if self.wedged {
            return Err(VendorError::Internal(
                "channel is wedged after a completion timeout",
            ));
        }
        if self.in_flight.is_some() {
            return Err(VendorError::Internal("a submission is already in flight"));
        }
        if signal == 0 {
            return Err(VendorError::InvalidArgument(
                "completion signal must be non-zero",
            ));
        }
        let push_gpu_va = binding
            .arena_gpu_va
            .checked_add(ARENA_PUSH_OFFSET)
            .ok_or(VendorError::Internal(
                "GPU virtual address space overflow",
            ))?;
        let completion_gpu_va = binding
            .arena_gpu_va
            .checked_add(ARENA_COMPLETION_OFFSET)
            .ok_or(VendorError::Internal(
                "GPU virtual address space overflow",
            ))?;
        let pushbuffer = push::semaphore_release_pushbuffer(completion_gpu_va, signal);
        let entry = push::gpfifo_entry(push_gpu_va, pushbuffer.len() as u64)
            .ok_or(VendorError::Internal(
                "pushbuffer does not fit a GPFIFO entry",
            ))?;
        self.put_count = self.put_count.wrapping_add(1);
        let put = self.put_count;

        // SAFETY: the arena and usermode mappings cover their spans for
        // the lifetime of the channel; the slots written here are
        // disjoint and owned by this submission spine.
        unsafe {
            let arena = binding.arena_cpu_base as *mut u8;
            std::ptr::copy_nonoverlapping(
                pushbuffer.as_ptr(),
                arena.add(ARENA_PUSH_OFFSET as usize),
                pushbuffer.len(),
            );
            std::ptr::write_volatile(
                arena.add(ARENA_COMPLETION_OFFSET as usize) as *mut u32,
                0,
            );
            std::ptr::copy_nonoverlapping(
                entry.as_ptr(),
                arena.add(ARENA_RING_OFFSET as usize),
                entry.len(),
            );
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            std::ptr::write_volatile(
                arena.add(ARENA_USERD_OFFSET as usize + channel::USERD_GP_PUT_OFFSET) as *mut u32,
                put,
            );
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            std::ptr::write_volatile(binding.doorbell as *mut u32, binding.token);
        }
        self.in_flight = Some(signal);
        Ok(())
    }

    /// Wait for the in-flight semaphore release to signal. Polls the
    /// completion slot sparsely (1 ms) — never a busy poll of the
    /// UVM-mapped slot. A timeout wedges the channel: the GPU may still
    /// be running, so no further submission is allowed until the device
    /// is torn down and re-opened.
    pub fn wait_completion(&mut self, timeout: Duration) -> Result<()> {
        let binding = *self
            .channel
            .as_ref()
            .ok_or(VendorError::Internal("no channel to wait on"))?;
        let signal = self
            .in_flight
            .ok_or(VendorError::Internal("no submission in flight"))?;
        let start = std::time::Instant::now();
        // SAFETY: the arena mapping covers the completion slot for the
        // lifetime of the channel.
        let slot = unsafe {
            (binding.arena_cpu_base as *const u8).add(ARENA_COMPLETION_OFFSET as usize) as *const u32
        };
        loop {
            // SAFETY: a single 32-bit volatile read of the slot.
            let value = unsafe { std::ptr::read_volatile(slot) };
            if value == signal {
                self.in_flight = None;
                return Ok(());
            }
            if start.elapsed() >= timeout {
                self.wedged = true;
                return Err(VendorError::Internal(
                    "completion timeout — channel wedged; do not submit again",
                ));
            }
            std::thread::sleep(COMPLETION_POLL_INTERVAL);
        }
    }

    /// Tear the live channel down in reverse acquisition order: schedule
    /// disable, UVM channel unregister, arena free, USERMODE unmap, then
    /// the RM objects (compute, channel, context, TSG, usermode).
    pub fn tear_down_channel(&mut self) -> Result<()> {
        let binding = self
            .channel
            .take()
            .ok_or(VendorError::Internal("no channel to tear down"))?;
        self.in_flight = None;
        let client = self.session.client_handle();
        self.session
            .gpfifo_schedule(binding.h_channel, false)
            .map_err(|e| rm_error("gpfifo schedule disable", e))?;
        self.session
            .unregister_channel(binding.h_channel)
            .map_err(|e| rm_error("uvm unregister channel", e))?;
        let mut arena = GpuMem {
            handle: u64::from(binding.arena_handle),
            gpu_va: binding.arena_gpu_va,
            size: ARENA_SIZE,
            cpu_ptr: None,
        };
        self.free_gpu(&mut arena)?;
        self.session
            .release(binding.usermode_base, channel::NV_USERMODE_SIZE)
            .map_err(|e| rm_error("release usermode", e))?;
        self.session
            .unmap_cpu(
                H_DEVICE,
                binding.h_usermode,
                binding.usermode_rm_address,
                binding.usermode_fd,
            )
            .map_err(|e| rm_error("unmap usermode", e))?;
        self.session
            .free_object(client, H_SUBDEVICE, binding.h_usermode)
            .map_err(|e| rm_error("free usermode", e))?;
        self.session
            .free_object(client, binding.h_tsg, binding.h_compute)
            .map_err(|e| rm_error("free compute", e))?;
        self.session
            .free_object(client, binding.h_tsg, binding.h_channel)
            .map_err(|e| rm_error("free channel", e))?;
        self.session
            .free_object(client, binding.h_tsg, binding.h_context)
            .map_err(|e| rm_error("free context share", e))?;
        self.session
            .free_object(client, H_DEVICE, binding.h_tsg)
            .map_err(|e| rm_error("free tsg", e))?;
        Ok(())
    }

    /// Best-effort reverse-order cleanup of a partially acquired channel
    /// bring-up. Errors are ignored: the session may already be poisoned,
    /// and closing the descriptors drops whatever RM still owns.
    fn abort_channel_bringup(&mut self, scratch: ChannelScratch) {
        let client = self.session.client_handle();
        if scratch.region_registered {
            let _ = self.session.unregister_channel(H_CHANNEL);
        }
        if scratch.channel_allocated {
            let _ = self.session.free_object(client, H_TSG, H_COMPUTE);
            let _ = self.session.free_object(client, H_TSG, H_CHANNEL);
        }
        if scratch.context_allocated {
            let _ = self.session.free_object(client, H_TSG, H_CONTEXT);
        }
        if scratch.tsg_allocated {
            let _ = self.session.free_object(client, H_DEVICE, H_TSG);
        }
        if let Some(mut arena) = scratch.arena {
            let _ = self.free_gpu(&mut arena);
        }
        if let Some(mapped) = scratch.usermode_mapped {
            let _ = self
                .session
                .release(scratch.usermode_base, channel::NV_USERMODE_SIZE);
            let _ = self
                .session
                .unmap_cpu(H_DEVICE, H_USERMODE, mapped.address, mapped.fd);
        }
        let _ = self.session.free_object(client, H_SUBDEVICE, H_USERMODE);
    }
}

/// Bookkeeping for one in-flight channel bring-up (rollback support).
#[derive(Default)]
struct ChannelScratch {
    /// Fixed CPU base of the USERMODE reservation.
    usermode_base: u64,
    usermode_mapped: Option<rm::MappedCpu>,
    tsg_allocated: bool,
    context_allocated: bool,
    arena: Option<GpuMem>,
    channel_allocated: bool,
    region_registered: bool,
}

impl Drop for NvidiaM1l {
    fn drop(&mut self) {
        // Release in reverse acquisition order; best effort because a
        // poisoned session refuses further ioctls and the kernel drops
        // the remaining objects when the descriptors close.
        if self.channel.is_some() {
            let _ = self.tear_down_channel();
        }
        let handles: Vec<u32> = self.allocations.keys().copied().collect();
        for h in handles {
            if let Some(alloc) = self.allocations.remove(&h) {
                if let Some(gpu_va) = alloc.gpu_va {
                    let _ = self.session.free_external_range(gpu_va);
                }
                if let Some(mapping) = alloc.mapping {
                    let _ = self.session.release(mapping.base, alloc.size);
                    let _ = self
                        .session
                        .unmap_cpu(H_DEVICE, h, mapping.rm_address, mapping.fd);
                }
                let _ = self
                    .session
                    .free_object(self.session.client_handle(), H_DEVICE, h);
            }
        }
        self.session.uvm_teardown();
        let client = self.session.client_handle();
        let _ = self.session.free_object(client, H_DEVICE, H_SUBDEVICE);
        let _ = self.session.free_object(client, client, H_DEVICE);
        let _ = self.session.free_object(client, 0, client);
    }
}

impl VendorDevice for NvidiaM1l {
    fn vendor(&self) -> VendorKind {
        VendorKind::Nvidia
    }

    fn device_name(&self) -> String {
        self.device_name.clone()
    }

    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem> {
        let aligned = page_align_up(size);
        if aligned == 0 || aligned > (1 << 40) {
            return Err(VendorError::InvalidArgument(
                "allocation size must be non-zero and below 1 TiB",
            ));
        }
        let gpu_base = if self.uvm_enabled() {
            let end = self
                .next_gpu_va
                .checked_add(aligned)
                .ok_or(VendorError::Internal(
                    "GPU virtual address space overflow",
                ))?;
            if self.next_gpu_va == 0 || end > self.gpu_va_limit {
                return Err(VendorError::Internal(
                    "GPU virtual address space exhausted",
                ));
            }
            Some(self.next_gpu_va)
        } else {
            None
        };
        let handle = self.next_handle();
        let allocation = self
            .session
            .alloc_memory(H_DEVICE, handle, aligned, false)
            .map_err(|e| rm_error("alloc memory", e))?;
        let returned = allocation.size;
        let gpu_va = if let Some(base) = gpu_base {
            let end = base
                .checked_add(returned)
                .ok_or(VendorError::Internal("GPU virtual address space overflow"))?;
            if end > self.gpu_va_limit {
                let _ = self
                    .session
                    .free_object(self.session.client_handle(), H_DEVICE, handle);
                return Err(VendorError::Internal(
                    "GPU virtual address space exhausted",
                ));
            }
            if let Err(e) = self.session.create_external_range(base, returned) {
                let _ = self
                    .session
                    .free_object(self.session.client_handle(), H_DEVICE, handle);
                return Err(rm_error("uvm create external range", e));
            }
            if let Err(e) = self.session.map_external_allocation(
                base,
                returned,
                0,
                handle,
                uvm::UVM_MAPPING_TYPE_READ_WRITE_ATOMIC,
            ) {
                let _ = self.session.free_external_range(base);
                let _ = self
                    .session
                    .free_object(self.session.client_handle(), H_DEVICE, handle);
                return Err(rm_error("uvm map external allocation", e));
            }
            self.next_gpu_va = end;
            Some(base)
        } else {
            None
        };
        self.allocations.insert(
            handle,
            Allocation {
                size: returned,
                mapping: None,
                gpu_va,
            },
        );
        Ok(GpuMem {
            handle: handle as u64,
            gpu_va: gpu_va.unwrap_or(0),
            size: returned,
            cpu_ptr: None,
        })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        let (h, len) = self.allocation_len(mem.handle)?;
        let (mapping, gpu_va) = {
            let alloc = self
                .allocations
                .get(&h)
                .ok_or(VendorError::Internal("unknown NVIDIA allocation handle"))?;
            (alloc.mapping, alloc.gpu_va)
        };
        // Reverse of the acquisition order: drop the GPU mapping first,
        // then the CPU mapping, then the RM memory object.
        if let Some(gpu_va) = gpu_va {
            self.session
                .free_external_range(gpu_va)
                .map_err(|e| rm_error("uvm free", e))?;
        }
        if mapping.is_some() {
            self.unmap_handle(h, len, None)?;
        }
        self.allocations.remove(&h);
        self.session
            .free_object(self.session.client_handle(), H_DEVICE, h)
            .map_err(|e| rm_error("free memory", e))
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        let (h, len) = self.allocation_len(mem.handle)?;
        if self
            .allocations
            .get(&h)
            .is_some_and(|alloc| alloc.mapping.is_some())
        {
            return Ok(());
        }
        self.map_handle(h, len, Some(mem))?;
        mem.size = len;
        Ok(())
    }

    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        let (h, len) = self.allocation_len(mem.handle)?;
        if !self
            .allocations
            .get(&h)
            .is_some_and(|alloc| alloc.mapping.is_some())
        {
            return Ok(());
        }
        self.unmap_handle(h, len, Some(mem))?;
        mem.size = len;
        Ok(())
    }

    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> Result<()> {
        if self.allocation_len(mem.handle)?.1 < data.len() as u64 {
            return Err(VendorError::InvalidArgument(
                "upload larger than allocation",
            ));
        }
        self.with_cpu_mapping(mem, |ptr, len| {
            if data.len() > len {
                return;
            }
            // SAFETY: `ptr` covers `len >= data.len()` bytes and is
            // exclusively borrowed for this copy.
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            }
        })
    }

    fn download(&mut self, mem: &GpuMem, dst: &mut [u8]) -> Result<()> {
        if self.allocation_len(mem.handle)?.1 < dst.len() as u64 {
            return Err(VendorError::InvalidArgument(
                "download larger than allocation",
            ));
        }
        let mut local = *mem;
        self.with_cpu_mapping(&mut local, |ptr, len| {
            if dst.len() > len {
                return;
            }
            // SAFETY: `ptr` covers `len >= dst.len()` bytes and is
            // exclusively borrowed for this copy.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, dst.as_mut_ptr(), dst.len());
            }
        })
    }

    fn load_program(&mut self, _prog: &CompiledProgram) -> Result<u64> {
        Err(VendorError::Unsupported(
            "native NAK code load — requires UVM GPU VA + channel allocation (next increment)",
        ))
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        Err(VendorError::Unsupported(
            "native QMD submit — requires channel/GPFIFO allocation (next increment)",
        ))
    }

    fn wait(&mut self, _sub: &Submission, _timeout: Duration) -> Result<()> {
        Err(VendorError::Unsupported(
            "native completion wait — follows channel submission",
        ))
    }
}

fn rm_error(context: &'static str, error: rm::RmError) -> VendorError {
    match error {
        rm::RmError::Io { op, source } => {
            VendorError::Io(op, source.raw_os_error().unwrap_or(0))
        }
        rm::RmError::Ioctl { rc, .. } => VendorError::Hardware(context, rc),
        rm::RmError::Status { status, .. } => VendorError::Hardware(context, status as i32),
        rm::RmError::Invalid(what) | rm::RmError::Identity(what) | rm::RmError::Device(what) => {
            VendorError::Internal(what)
        }
    }
}

/// Open the RM session for the card behind `node`.
///
/// For a DRM render node we resolve its PCI address through sysfs and
/// pick the `/dev/nvidiaN` whose RM card info reports that address. When
/// the node is a `/dev/nvidiaN` path, that minor is tried first. Without
/// a resolvable PCI address the first openable card is used.
fn open_card(node: &str) -> Result<rm::RmSession> {
    let bdf = node_bdf(node);
    let mut candidates = Vec::new();
    if let Some(minor) = nvidia_node_minor(node) {
        candidates.push(format!("/dev/nvidia{minor}"));
    }
    for minor in 0..32 {
        let path = format!("/dev/nvidia{minor}");
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    let mut last_error = None;
    for dev in candidates {
        if !std::path::Path::new(&dev).exists() {
            continue;
        }
        match rm::RmSession::open(
            Box::new(rm::LinuxRmOps),
            "/dev/nvidiactl",
            &dev,
            m1l::NVIDIA_PCI_VENDOR_ID,
            None,
        ) {
            Ok(session) => {
                if let Some((domain, bus, slot, function)) = bdf {
                    let card = session.card();
                    if (card.domain, card.bus, card.slot, card.function)
                        != (domain, bus, slot, function)
                    {
                        // Wrong card behind this minor: drop closes the fds.
                        continue;
                    }
                }
                return Ok(session);
            }
            Err(error) => last_error = Some(error),
        }
    }
    match last_error {
        Some(error) => Err(rm_error("open nvidia RM", error)),
        None => Err(VendorError::Io("open nvidia device", 2)),
    }
}

fn nvidia_node_minor(node: &str) -> Option<u32> {
    let name = std::path::Path::new(node).file_name()?.to_str()?;
    name.strip_prefix("nvidia")?.parse().ok()
}

fn node_bdf(node: &str) -> Option<(u32, u8, u8, u8)> {
    let name = std::path::Path::new(node).file_name()?.to_str()?;
    if !name.starts_with("renderD") {
        return None;
    }
    let link = std::fs::canonicalize(format!("/sys/class/drm/{name}/device")).ok()?;
    parse_bdf(link.file_name()?.to_str()?)
}

fn parse_bdf(text: &str) -> Option<(u32, u8, u8, u8)> {
    let (domain, rest) = text.split_once(':')?;
    let (bus, rest) = rest.split_once(':')?;
    let (slot, function) = rest.split_once('.')?;
    Some((
        u32::from_str_radix(domain, 16).ok()?,
        u8::from_str_radix(bus, 16).ok()?,
        u8::from_str_radix(slot, 16).ok()?,
        u8::from_str_radix(function, 16).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_bdf_parsing() {
        assert_eq!(parse_bdf("0000:01:00.0"), Some((0, 1, 0, 0)));
        assert_eq!(parse_bdf("0000:3b:1f.4"), Some((0, 0x3b, 0x1f, 4)));
        assert_eq!(parse_bdf("nvidia0"), None);
        assert_eq!(nvidia_node_minor("/dev/nvidia3"), Some(3));
        assert_eq!(nvidia_node_minor("/dev/dri/renderD128"), None);
    }
}
