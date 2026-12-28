//! NVIDIA channel / GPFIFO submission ABI: the object chain a GPFIFO
//! channel needs (USERMODE, TSG, context share, channel, compute GR),
//! the RM control calls that size / tokenise / schedule it, and the UVM
//! registration of its context region.
//!
//! The profile encoded here is the one proven by the M1L bring-up on the
//! RTX 5060 test host (GB206, driver 620.85.02):
//!
//!   * `TURING_USERMODE_A` (no parameter block) under the subdevice; its
//!     64 KiB CPU mapping carries the doorbell at offset
//!     `NVC361_NOTIFY_CHANNEL_PENDING` and the USERD pointers
//!     `GPGet`/`GPPut` inside the `NVC56F_CONTROL` view.
//!   * `KEPLER_CHANNEL_GROUP_A` (time-slice group) under the **device**
//!     with the UVM VASpace handle and the graphics engine type.
//!   * `FERMI_CONTEXT_SHARE_A` under the TSG with the same VASpace.
//!   * `AMPERE_CHANNEL_GPFIFO_A` under the TSG: an 8-entry GPFIFO ring at
//!     `gp_fifo_offset` (a GPU virtual address inside the arena
//!     allocation), USERD memory at a 512-aligned arena offset, the
//!     `DELAY_CHANNEL_SCHEDULING | CLIENT_MAP_FIFO` flag word, and
//!     `subDeviceId = 1 << slot`.
//!   * the compute GR object under the **channel** with
//!     `NV_GR_ALLOCATION_PARAMETERS { version: 2, size: 16 }`.
//!   * `NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE` on the subdevice sizes the
//!     context region; `UVM_REGISTER_CHANNEL` then maps that region for
//!     the channel. `GET_CTX_BUFFER_INFO` is denied (0x1B) on this path,
//!     so the region length is the reported total rounded up to 2 MiB.
//!   * `NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN` on the channel and
//!     `NVA06F_CTRL_CMD_GPFIFO_SCHEDULE { bEnable: 1 }` finish the
//!     bring-up. Publication (ring entries, doorbell ring, completion
//!     wait) builds on this in the next increment.
//!
//! Wire structures are plain `#[repr(C)]` layouts pinned by the layout
//! tests at the bottom of this file to the driver 620.85.02 probe.

use super::rm::{RmError, RmResult, RmSession};

/// RM object classes on the channel path.
pub const TURING_USERMODE_A: u32 = 0xc461;
pub const KEPLER_CHANNEL_GROUP_A: u32 = 0xa06c;
pub const FERMI_CONTEXT_SHARE_A: u32 = 0x9067;
pub const AMPERE_CHANNEL_GPFIFO_A: u32 = 0xc56f;
/// Ada compute class. Other generations use their own class id (GB206 is
/// `m1l::GB206_COMPUTE_CLASS`); [`RmSession::alloc_compute`] takes the id.
pub const ADA_COMPUTE_A: u32 = 0xc9c0;

/// RM control commands on the channel path.
pub const NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE: u32 = 0x2080_1218;
pub const NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN: u32 = 0xc36f_0108;
pub const NVA06F_CTRL_CMD_GPFIFO_SCHEDULE: u32 = 0xa06f_0103;
/// TSG bind commands (`NVA06C` carries the bind; the parameter struct is
/// the `NVA06F` one — a cross-class profile pinned by the driver probe).
pub const NVA06C_CTRL_CMD_BIND: u32 = 0xa06c_0102;
pub const NVA06F_CTRL_CMD_BIND: u32 = 0xa06f_0104;

/// `NV2080_ENGINE_TYPE_GRAPHICS`.
pub const NV2080_ENGINE_TYPE_GRAPHICS: u32 = 0x1;

/// Channel allocation flags: `NVOS04_FLAGS_DELAY_CHANNEL_SCHEDULING_TRUE`
/// (bit 6) and `NVOS04_FLAGS_CHANNEL_CLIENT_MAP_FIFO_TRUE` (bit 24).
pub const NVOS04_FLAGS_DELAY_CHANNEL_SCHEDULING_TRUE: u32 = 0x1;
pub const NVOS04_FLAGS_DELAY_CHANNEL_SCHEDULING_SHIFT: u32 = 0x6;
pub const NVOS04_FLAGS_CHANNEL_CLIENT_MAP_FIFO_TRUE: u32 = 0x1;
pub const NVOS04_FLAGS_CHANNEL_CLIENT_MAP_FIFO_SHIFT: u32 = 0x18;
/// The flag word the proven channel profile sends.
pub const CHANNEL_ALLOC_FLAGS: u32 = (NVOS04_FLAGS_DELAY_CHANNEL_SCHEDULING_TRUE
    << NVOS04_FLAGS_DELAY_CHANNEL_SCHEDULING_SHIFT)
    | (NVOS04_FLAGS_CHANNEL_CLIENT_MAP_FIFO_TRUE << NVOS04_FLAGS_CHANNEL_CLIENT_MAP_FIFO_SHIFT);

/// `NV_MAX_SUBDEVICES` entries in the channel USERD arrays.
pub const NV_MAX_SUBDEVICES: usize = 8;

/// `TURING_USERMODE_A` mapping size (`NVC361_NV_USERMODE__SIZE`).
pub const NV_USERMODE_SIZE: u64 = 0x1_0000;
/// Doorbell offset inside the usermode mapping
/// (`NVC361_NOTIFY_CHANNEL_PENDING`).
pub const NOTIFY_CHANNEL_PENDING_OFFSET: u64 = 0x90;

/// USERD pointer offsets inside the `NVC56F_CONTROL` view.
pub const USERD_GP_GET_OFFSET: usize = 0x88;
pub const USERD_GP_PUT_OFFSET: usize = 0x8c;
/// The proven channel profile fixes the ring at eight entries.
pub const GPFIFO_ENTRIES: u32 = 8;

// ---------------------------------------------------------------------------
// Wire structures (NVIDIA UAPI, driver 620.85.02 layouts)
// ---------------------------------------------------------------------------

/// `NV_CHANNEL_GROUP_ALLOCATION_PARAMETERS` (KEPLER_CHANNEL_GROUP_A).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NvChannelGroupAllocationParams {
    pub h_object_error: u32,
    pub h_object_ecc_error: u32,
    pub h_va_space: u32,
    pub engine_type: u32,
    pub b_is_calling_context_vgpu_plugin: u8,
    _pad0: [u8; 3],
    pub reserved: u32,
    _pad1: [u8; 4],
    pub internal_flags: u32,
}

/// `NV_CTXSHARE_ALLOCATION_PARAMETERS` (FERMI_CONTEXT_SHARE_A).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NvCtxShareAllocationParams {
    pub h_va_space: u32,
    pub flags: u32,
    pub subctx_id: u32,
    _pad0: u32,
}

/// `NV_GR_ALLOCATION_PARAMETERS` (compute GR objects).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NvGrAllocationParams {
    pub version: u32,
    pub flags: u32,
    pub size: u32,
    pub caps: u32,
}

/// `NV_CHANNEL_ALLOC_PARAMS` (AMPERE_CHANNEL_GPFIFO_A). The fields past
/// `h_object_ecc_error` (instance / userd / notifier memory descriptors,
/// encryption material, process ids) stay zero in the proven profile;
/// only the ring, USERD and identity fields are named here.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NvChannelAllocParams {
    pub h_object_error: u32,
    pub h_object_buffer: u32,
    /// GPU virtual address of the first GPFIFO ring entry.
    pub gp_fifo_offset: u64,
    pub gp_fifo_entries: u32,
    pub flags: u32,
    pub h_context_share: u32,
    pub h_va_space: u32,
    pub h_handle_va_space: u32,
    pub h_userd_memory: [u32; NV_MAX_SUBDEVICES],
    pub userd_offset: [u64; NV_MAX_SUBDEVICES],
    pub engine_type: u32,
    pub cid: u32,
    /// Subdevice mask: `1 << slot`.
    pub sub_device_id: u32,
    pub h_object_ecc_error: u32,
    /// Instance / userd / notifier memory descriptors and the encryption
    /// / process-id tail (zero in the proven profile).
    _tail: [u8; 376 - 152],
}

impl Default for NvChannelAllocParams {
    fn default() -> Self {
        Self {
            h_object_error: 0,
            h_object_buffer: 0,
            gp_fifo_offset: 0,
            gp_fifo_entries: 0,
            flags: 0,
            h_context_share: 0,
            h_va_space: 0,
            h_handle_va_space: 0,
            h_userd_memory: [0; NV_MAX_SUBDEVICES],
            userd_offset: [0; NV_MAX_SUBDEVICES],
            engine_type: 0,
            cid: 0,
            sub_device_id: 0,
            h_object_ecc_error: 0,
            _tail: [0; 376 - 152],
        }
    }
}

/// `NV2080_CTRL_GR_GET_CTX_BUFFER_SIZE_PARAMS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Nv2080CtrlGrGetCtxBufferSizeParams {
    pub h_channel: u32,
    _pad0: u32,
    /// Output: total context buffer size in bytes.
    pub total_buffer_size: u64,
}

/// `NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN_PARAMS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Nvc36fGpfifoGetWorkSubmitTokenParams {
    /// Output: the work submit token RM assigns to the channel.
    pub work_submit_token: u32,
}

/// `NVA06F_CTRL_GPFIFO_SCHEDULE_PARAMS` (3 bytes, alignment 1).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Nva06fGpfifoScheduleParams {
    pub b_enable: u8,
    pub b_skip_submit: u8,
    pub b_skip_enable: u8,
}

/// `NVA06F_CTRL_BIND_PARAMS` (also used by `NVA06C_CTRL_CMD_BIND`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Nva06fBindParams {
    pub engine_type: u32,
}

/// `NVC56F_CONTROL`: the 512-byte USERD view. Only the two GPFIFO
/// pointers are named; everything else stays opaque to this layer.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Nvc56fControl {
    _head: [u8; USERD_GP_GET_OFFSET],
    /// GPFIFO get pointer (bytes into the ring).
    pub gp_get: u32,
    /// GPFIFO put pointer (bytes into the ring).
    pub gp_put: u32,
    _rest: [u8; 512 - USERD_GP_PUT_OFFSET - 4],
}

impl Default for Nvc56fControl {
    fn default() -> Self {
        Self {
            _head: [0; USERD_GP_GET_OFFSET],
            gp_get: 0,
            gp_put: 0,
            _rest: [0; 512 - USERD_GP_PUT_OFFSET - 4],
        }
    }
}

/// The ring / USERD placement of one channel inside its arena allocation.
#[derive(Clone, Copy, Debug)]
pub struct ChannelRingConfig {
    /// GPU virtual address of the first ring entry (arena GPU base +
    /// ring offset; the offset itself must be 8-aligned).
    pub gp_fifo_offset: u64,
    /// RM memory handle backing the USERD (the arena allocation).
    pub h_userd_memory: u32,
    /// Byte offset of the USERD inside the arena; must be 512-aligned and
    /// must not overlap the ring.
    pub userd_offset: u64,
    /// Subdevice slot the channel runs on; `subDeviceId = 1 << slot`.
    pub slot: u32,
}

// ---------------------------------------------------------------------------
// RmSession channel methods
// ---------------------------------------------------------------------------

impl RmSession {
    fn require_subdevice(&self) -> RmResult<u32> {
        match (self.h_device, self.h_subdevice) {
            (Some(_), Some(h)) => Ok(h),
            _ => Err(RmError::Invalid(
                "device and subdevice must be allocated first",
            )),
        }
    }

    fn require_device(&self) -> RmResult<u32> {
        self.h_device
            .ok_or(RmError::Invalid("device must be allocated first"))
    }

    /// Allocate the `TURING_USERMODE_A` object under the subdevice (no
    /// parameter block). Its CPU mapping carries the doorbell and USERD.
    pub fn alloc_usermode(&mut self, h_usermode: u32) -> RmResult<()> {
        self.check_alive()?;
        let h_subdevice = self.require_subdevice()?;
        if h_usermode == 0 || h_usermode == h_subdevice {
            return Err(RmError::Invalid(
                "usermode handle must be distinct and non-zero",
            ));
        }
        self.rm_alloc_empty(
            self.h_client,
            h_subdevice,
            h_usermode,
            TURING_USERMODE_A,
            "alloc usermode",
        )?;
        Ok(())
    }

    /// Allocate the `KEPLER_CHANNEL_GROUP_A` (TSG) under the **device**
    /// with the UVM VASpace handle and the graphics engine type.
    pub fn alloc_tsg(&mut self, h_tsg: u32, h_va_space: u32) -> RmResult<()> {
        self.check_alive()?;
        let h_device = self.require_device()?;
        if h_tsg == 0 || h_tsg == h_device || h_va_space == 0 {
            return Err(RmError::Invalid(
                "tsg handle must be distinct and the vaspace non-zero",
            ));
        }
        let mut params = NvChannelGroupAllocationParams {
            h_va_space,
            engine_type: NV2080_ENGINE_TYPE_GRAPHICS,
            ..NvChannelGroupAllocationParams::default()
        };
        self.rm_alloc(
            self.h_client,
            h_device,
            h_tsg,
            KEPLER_CHANNEL_GROUP_A,
            &mut params,
            "alloc tsg",
        )?;
        Ok(())
    }

    /// Allocate the `FERMI_CONTEXT_SHARE_A` object under the TSG.
    pub fn alloc_context_share(
        &mut self,
        h_context: u32,
        h_tsg: u32,
        h_va_space: u32,
    ) -> RmResult<()> {
        self.check_alive()?;
        if h_context == 0 || h_context == h_tsg || h_va_space == 0 {
            return Err(RmError::Invalid(
                "context handle must be distinct and the vaspace non-zero",
            ));
        }
        let mut params = NvCtxShareAllocationParams {
            h_va_space,
            // NV_CTXSHARE_ALLOCATION_FLAGS_SUBCONTEXT_SYNC is 0, so the
            // field_set of the proven profile yields a zero word.
            flags: 0,
            subctx_id: 0,
            _pad0: 0,
        };
        self.rm_alloc(
            self.h_client,
            h_tsg,
            h_context,
            FERMI_CONTEXT_SHARE_A,
            &mut params,
            "alloc context share",
        )?;
        Ok(())
    }

    /// Allocate the `AMPERE_CHANNEL_GPFIFO_A` channel under the TSG with
    /// the proven ring / USERD / flag profile.
    pub fn alloc_channel(
        &mut self,
        h_channel: u32,
        h_tsg: u32,
        h_context: u32,
        ring: ChannelRingConfig,
    ) -> RmResult<()> {
        self.check_alive()?;
        if h_channel == 0 || h_channel == h_tsg || h_context == 0 || h_context == h_channel {
            return Err(RmError::Invalid(
                "channel handles must be distinct and non-zero",
            ));
        }
        if ring.gp_fifo_offset == 0 || ring.gp_fifo_offset % 8 != 0 {
            return Err(RmError::Invalid(
                "gp fifo offset must be a non-zero multiple of 8",
            ));
        }
        if ring.h_userd_memory == 0 || ring.userd_offset % 512 != 0 {
            return Err(RmError::Invalid(
                "userd memory handle must be non-zero and offset 512-aligned",
            ));
        }
        if ring.slot >= NV_MAX_SUBDEVICES as u32 {
            return Err(RmError::Invalid("subdevice slot out of range"));
        }
        let mut params = NvChannelAllocParams {
            gp_fifo_offset: ring.gp_fifo_offset,
            gp_fifo_entries: GPFIFO_ENTRIES,
            flags: CHANNEL_ALLOC_FLAGS,
            h_context_share: h_context,
            h_va_space: 0,
            h_handle_va_space: 0,
            engine_type: NV2080_ENGINE_TYPE_GRAPHICS,
            sub_device_id: 1 << ring.slot,
            ..NvChannelAllocParams::default()
        };
        params.h_userd_memory[ring.slot as usize] = ring.h_userd_memory;
        params.userd_offset[ring.slot as usize] = ring.userd_offset;
        self.rm_alloc(
            self.h_client,
            h_tsg,
            h_channel,
            AMPERE_CHANNEL_GPFIFO_A,
            &mut params,
            "alloc channel",
        )?;
        Ok(())
    }

    /// Allocate a compute GR object (class `compute_class`, e.g.
    /// [`super::m1l::GB206_COMPUTE_CLASS`]) under `h_parent` — the proven
    /// profile parents it on the channel — with
    /// `NV_GR_ALLOCATION_PARAMETERS { version: 2, size: 16 }`.
    pub fn alloc_compute(
        &mut self,
        h_compute: u32,
        h_parent: u32,
        compute_class: u32,
    ) -> RmResult<()> {
        self.check_alive()?;
        if h_compute == 0 || h_compute == h_parent {
            return Err(RmError::Invalid(
                "compute handle must be distinct and non-zero",
            ));
        }
        let mut params = NvGrAllocationParams {
            version: 2,
            flags: 0,
            size: std::mem::size_of::<NvGrAllocationParams>() as u32,
            caps: 0,
        };
        self.rm_alloc(
            self.h_client,
            h_parent,
            h_compute,
            compute_class,
            &mut params,
            "alloc compute",
        )?;
        Ok(())
    }

    /// `NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE` on the subdevice: total
    /// context buffer size the channel needs.
    pub fn get_ctx_buffer_size(&mut self, h_channel: u32) -> RmResult<u64> {
        self.check_alive()?;
        let h_subdevice = self.require_subdevice()?;
        if h_channel == 0 {
            return Err(RmError::Invalid("channel handle must be non-zero"));
        }
        let mut params = Nv2080CtrlGrGetCtxBufferSizeParams {
            h_channel,
            ..Nv2080CtrlGrGetCtxBufferSizeParams::default()
        };
        self.rm_control(
            h_subdevice,
            NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE,
            &mut params,
            "get ctx buffer size",
        )?;
        if params.h_channel != h_channel {
            self.failed = true;
            return Err(RmError::Identity(
                "ctx buffer size reply echoed another channel",
            ));
        }
        Ok(params.total_buffer_size)
    }

    /// `NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN` on the channel.
    pub fn get_work_submit_token(&mut self, h_channel: u32) -> RmResult<u32> {
        self.check_alive()?;
        if h_channel == 0 {
            return Err(RmError::Invalid("channel handle must be non-zero"));
        }
        let mut params = Nvc36fGpfifoGetWorkSubmitTokenParams::default();
        self.rm_control(
            h_channel,
            NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN,
            &mut params,
            "get work submit token",
        )?;
        Ok(params.work_submit_token)
    }

    /// `NVA06C_CTRL_CMD_BIND` on the TSG (optional in the proven profile;
    /// kept for parity with the reference scheduling plan).
    pub fn bind_tsg(&mut self, h_tsg: u32) -> RmResult<()> {
        self.check_alive()?;
        if h_tsg == 0 {
            return Err(RmError::Invalid("tsg handle must be non-zero"));
        }
        let mut params = Nva06fBindParams {
            engine_type: NV2080_ENGINE_TYPE_GRAPHICS,
        };
        self.rm_control(h_tsg, NVA06C_CTRL_CMD_BIND, &mut params, "bind tsg")
    }

    /// `NVA06F_CTRL_CMD_GPFIFO_SCHEDULE` on the channel: enable (or
    /// disable) GPFIFO scheduling.
    pub fn gpfifo_schedule(&mut self, h_channel: u32, enable: bool) -> RmResult<()> {
        self.check_alive()?;
        if h_channel == 0 {
            return Err(RmError::Invalid("channel handle must be non-zero"));
        }
        let mut params = Nva06fGpfifoScheduleParams {
            b_enable: u8::from(enable),
            b_skip_submit: 0,
            b_skip_enable: 0,
        };
        self.rm_control(
            h_channel,
            NVA06F_CTRL_CMD_GPFIFO_SCHEDULE,
            &mut params,
            "gpfifo schedule",
        )
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn wire_layouts_match_driver_620_probe() {
        assert_eq!(size_of::<NvChannelGroupAllocationParams>(), 32);
        assert_eq!(
            offset_of!(NvChannelGroupAllocationParams, h_object_error),
            0
        );
        assert_eq!(
            offset_of!(NvChannelGroupAllocationParams, h_object_ecc_error),
            4
        );
        assert_eq!(offset_of!(NvChannelGroupAllocationParams, h_va_space), 8);
        assert_eq!(offset_of!(NvChannelGroupAllocationParams, engine_type), 12);
        assert_eq!(
            offset_of!(
                NvChannelGroupAllocationParams,
                b_is_calling_context_vgpu_plugin
            ),
            16
        );
        assert_eq!(offset_of!(NvChannelGroupAllocationParams, reserved), 20);
        assert_eq!(
            offset_of!(NvChannelGroupAllocationParams, internal_flags),
            28
        );

        assert_eq!(size_of::<NvCtxShareAllocationParams>(), 16);
        assert_eq!(offset_of!(NvCtxShareAllocationParams, h_va_space), 0);
        assert_eq!(offset_of!(NvCtxShareAllocationParams, flags), 4);
        assert_eq!(offset_of!(NvCtxShareAllocationParams, subctx_id), 8);

        assert_eq!(size_of::<NvGrAllocationParams>(), 16);
        assert_eq!(offset_of!(NvGrAllocationParams, version), 0);
        assert_eq!(offset_of!(NvGrAllocationParams, flags), 4);
        assert_eq!(offset_of!(NvGrAllocationParams, size), 8);
        assert_eq!(offset_of!(NvGrAllocationParams, caps), 12);

        assert_eq!(size_of::<NvChannelAllocParams>(), 376);
        assert_eq!(offset_of!(NvChannelAllocParams, h_object_error), 0);
        assert_eq!(offset_of!(NvChannelAllocParams, h_object_buffer), 4);
        assert_eq!(offset_of!(NvChannelAllocParams, gp_fifo_offset), 8);
        assert_eq!(offset_of!(NvChannelAllocParams, gp_fifo_entries), 16);
        assert_eq!(offset_of!(NvChannelAllocParams, flags), 20);
        assert_eq!(offset_of!(NvChannelAllocParams, h_context_share), 24);
        assert_eq!(offset_of!(NvChannelAllocParams, h_va_space), 28);
        assert_eq!(offset_of!(NvChannelAllocParams, h_handle_va_space), 32);
        assert_eq!(offset_of!(NvChannelAllocParams, h_userd_memory), 36);
        assert_eq!(offset_of!(NvChannelAllocParams, userd_offset), 72);
        assert_eq!(offset_of!(NvChannelAllocParams, engine_type), 136);
        assert_eq!(offset_of!(NvChannelAllocParams, cid), 140);
        assert_eq!(offset_of!(NvChannelAllocParams, sub_device_id), 144);
        assert_eq!(offset_of!(NvChannelAllocParams, h_object_ecc_error), 148);

        assert_eq!(size_of::<Nv2080CtrlGrGetCtxBufferSizeParams>(), 16);
        assert_eq!(offset_of!(Nv2080CtrlGrGetCtxBufferSizeParams, h_channel), 0);
        assert_eq!(
            offset_of!(Nv2080CtrlGrGetCtxBufferSizeParams, total_buffer_size),
            8
        );

        assert_eq!(size_of::<Nvc36fGpfifoGetWorkSubmitTokenParams>(), 4);
        assert_eq!(size_of::<Nva06fGpfifoScheduleParams>(), 3);
        assert_eq!(offset_of!(Nva06fGpfifoScheduleParams, b_enable), 0);
        assert_eq!(offset_of!(Nva06fGpfifoScheduleParams, b_skip_submit), 1);
        assert_eq!(offset_of!(Nva06fGpfifoScheduleParams, b_skip_enable), 2);

        assert_eq!(size_of::<Nva06fBindParams>(), 4);

        assert_eq!(size_of::<Nvc56fControl>(), 512);
        assert_eq!(offset_of!(Nvc56fControl, gp_get), 0x88);
        assert_eq!(offset_of!(Nvc56fControl, gp_put), 0x8c);
    }

    #[test]
    fn channel_flag_word_matches_proven_profile() {
        assert_eq!(CHANNEL_ALLOC_FLAGS, 0x0100_0040);
        assert_eq!(NV_USERMODE_SIZE, 0x1_0000);
        assert_eq!(NOTIFY_CHANNEL_PENDING_OFFSET, 0x90);
        assert_eq!(GPFIFO_ENTRIES, 8);
        assert_eq!(NVA06C_CTRL_CMD_BIND, 0xa06c_0102);
        assert_eq!(NVA06F_CTRL_CMD_GPFIFO_SCHEDULE, 0xa06f_0103);
        assert_eq!(NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN, 0xc36f_0108);
        assert_eq!(NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE, 0x2080_1218);
    }
}
