//! NVIDIA Unified Virtual Memory (UVM) layer: GPU virtual address space
//! registration and external allocation mappings.
//!
//! This module encodes the UVM iochar ABI used by the open kernel modules
//! (`/dev/nvidia-uvm`) and implements the proven bring-up order on top of
//! [`RmSession`]:
//!
//!   1. `UVM_INITIALIZE` on the first `/dev/nvidia-uvm` descriptor.
//!   2. `UVM_MM_INITIALIZE` on a second `/dev/nvidia-uvm` descriptor with
//!      the first descriptor as `uvmFd`.
//!   3. Query the GPU UUID from RM (`NV2080_CTRL_CMD_GPU_GET_GID_INFO` on
//!      the subdevice) and `UVM_REGISTER_GPU`.
//!   4. Allocate an externally owned `FERMI_VASPACE_A` object under the
//!      device and `UVM_REGISTER_GPU_VASPACE` it.
//!   5. For each allocation: `UVM_CREATE_EXTERNAL_RANGE` on the GPU VA
//!      span, then `UVM_MAP_EXTERNAL_ALLOCATION` with the RM memory handle.
//!      Teardown is `UVM_FREE` on the same base.
//!
//! The ioctl request codes are the raw numbers the driver expects (UVM does
//! not use the `_IOWR` encoding of the rest of the NVIDIA ioctls); the wire
//! structures are plain `#[repr(C)]` layouts pinned by the layout tests at
//! the bottom of this file to the values recorded on driver 620.85.02.

use super::rm::{
    NV_OK, NV_WARN_NOTHING_TO_DO, O_CLOEXEC, O_RDWR, PAGE, RmError, RmOps, RmResult, RmSession,
};

/// UVM device node opened for the device-side operations.
pub const UVM_DEVICE_PATH: &str = "/dev/nvidia-uvm";

/// Raw UVM ioctl request codes (driver 620.85.02, x86_64).
pub const UVM_INITIALIZE: u64 = 0x3000_0001;
pub const UVM_MM_INITIALIZE: u64 = 0x4b;
pub const UVM_REGISTER_GPU: u64 = 0x25;
pub const UVM_UNREGISTER_GPU: u64 = 0x26;
pub const UVM_REGISTER_GPU_VASPACE: u64 = 0x19;
pub const UVM_UNREGISTER_GPU_VASPACE: u64 = 0x1a;
pub const UVM_REGISTER_CHANNEL: u64 = 0x1b;
pub const UVM_UNREGISTER_CHANNEL: u64 = 0x1c;
pub const UVM_MAP_EXTERNAL_ALLOCATION: u64 = 0x21;
pub const UVM_FREE: u64 = 0x22;
pub const UVM_CREATE_EXTERNAL_RANGE: u64 = 0x49;

/// Maximum number of GPUs in one UVM mapping attribute array.
pub const UVM_MAX_GPUS: usize = 256;

/// `UvmGpuMappingType` values (nv_uvm_user_types.h).
pub const UVM_MAPPING_TYPE_READ_WRITE_ATOMIC: u32 = 1;
pub const UVM_MAPPING_TYPE_READ_WRITE: u32 = 2;
pub const UVM_MAPPING_TYPE_READ_ONLY: u32 = 3;

/// `FERMI_VASPACE_A` RM class and allocation flags.
pub const FERMI_VASPACE_A: u32 = 37105;
pub const NV_VASPACE_ALLOCATION_FLAGS_IS_EXTERNALLY_OWNED: u32 = 8;
pub const NV_VASPACE_ALLOCATION_INDEX_GPU_NEW: u32 = 0;

/// `NV2080_CTRL_CMD_GPU_GET_GID_INFO` and its GPU/SHA1/binary flag word.
pub const NV2080_CTRL_CMD_GPU_GET_GID_INFO: u32 = 0x2080_014a;
pub const NV2080_GPU_GET_GID_FLAGS_GPU_SHA1_BINARY: u32 = 2;

// ---------------------------------------------------------------------------
// Wire structures (NVIDIA UVM UAPI, driver 620.85.02 layouts)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmInitializeParams {
    pub flags: u64,
    pub rm_status: u32,
    pub _pad0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmMmInitializeParams {
    pub uvm_fd: i32,
    pub rm_status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmRegisterGpuParams {
    pub gpu_uuid: [u8; 16],
    pub numa_enabled: u8,
    pub _pad0: [u8; 3],
    pub numa_node_id: i32,
    pub rm_ctrl_fd: i32,
    pub h_client: u32,
    pub h_smc_part_ref: u32,
    pub rm_status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmUnregisterGpuParams {
    pub gpu_uuid: [u8; 16],
    pub rm_status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmRegisterGpuVaspaceParams {
    pub gpu_uuid: [u8; 16],
    pub rm_ctrl_fd: i32,
    pub h_client: u32,
    pub h_va_space: u32,
    pub rm_status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmUnregisterGpuVaspaceParams {
    pub gpu_uuid: [u8; 16],
    pub rm_status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmCreateExternalRangeParams {
    pub base: u64,
    pub length: u64,
    pub rm_status: u32,
    pub _pad0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmFreeParams {
    pub base: u64,
    pub rm_status: u32,
    pub _pad0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmGpuMappingAttributes {
    pub gpu_uuid: [u8; 16],
    pub gpu_mapping_type: u32,
    pub gpu_caching_type: u32,
    pub gpu_format_type: u32,
    pub gpu_element_bits: u32,
    pub gpu_compression_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UvmMapExternalAllocationParams {
    pub base: u64,
    pub length: u64,
    pub offset: u64,
    pub per_gpu_attributes: [UvmGpuMappingAttributes; UVM_MAX_GPUS],
    pub gpu_attributes_count: u64,
    pub rm_ctrl_fd: i32,
    pub h_client: u32,
    pub h_memory: u32,
    pub rm_status: u32,
}

impl Default for UvmMapExternalAllocationParams {
    fn default() -> Self {
        Self {
            base: 0,
            length: 0,
            offset: 0,
            per_gpu_attributes: [UvmGpuMappingAttributes::default(); UVM_MAX_GPUS],
            gpu_attributes_count: 0,
            rm_ctrl_fd: 0,
            h_client: 0,
            h_memory: 0,
            rm_status: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmRegisterChannelParams {
    pub gpu_uuid: [u8; 16],
    pub rm_ctrl_fd: i32,
    pub h_client: u32,
    pub h_channel: u32,
    pub _pad0: u32,
    pub base: u64,
    pub length: u64,
    pub rm_status: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UvmUnregisterChannelParams {
    pub h_client: u32,
    pub h_channel: u32,
    pub rm_status: u32,
}

/// `NV_VASPACE_ALLOCATION_PARAMETERS` (FERMI_VASPACE_A).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NvVaspaceAllocationParams {
    pub index: u32,
    pub flags: u32,
    pub va_size: u64,
    pub va_start_internal: u64,
    pub va_limit_internal: u64,
    pub big_page_size: u32,
    pub _pad0: u32,
    pub va_base: u64,
    pub pasid: u32,
    pub _pad1: u32,
}

/// `NV2080_CTRL_GPU_GET_GID_INFO_PARAMS` (GPU UUID query).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Nv2080CtrlGpuGetGidInfoParams {
    pub index: u32,
    pub flags: u32,
    pub length: u32,
    pub data: [u8; 256],
}

impl Default for Nv2080CtrlGpuGetGidInfoParams {
    fn default() -> Self {
        Self {
            index: 0,
            flags: 0,
            length: 0,
            data: [0; 256],
        }
    }
}

/// UVM state owned by an [`RmSession`]: descriptors, registered GPU UUID,
/// VASpace handle and its virtual address window `[va_base, va_limit)`.
pub(crate) struct UvmState {
    uvm_fd: i32,
    uvm_mm_fd: i32,
    gpu_uuid: Option<[u8; 16]>,
    h_vas: Option<u32>,
    va_base: u64,
    va_limit: u64,
    gpu_registered: bool,
    vaspace_registered: bool,
    /// Channels registered with UVM in registration order (teardown
    /// unregisters them in reverse before the VASpace is torn down).
    channels: Vec<u32>,
}

impl UvmState {
    pub(crate) fn new() -> Self {
        Self {
            uvm_fd: -1,
            uvm_mm_fd: -1,
            gpu_uuid: None,
            h_vas: None,
            va_base: 0,
            va_limit: 0,
            gpu_registered: false,
            vaspace_registered: false,
            channels: Vec::new(),
        }
    }

    pub(crate) fn close_fds(&mut self, ops: &mut dyn RmOps) {
        if self.uvm_mm_fd >= 0 {
            let _ = ops.close(self.uvm_mm_fd);
            self.uvm_mm_fd = -1;
        }
        if self.uvm_fd >= 0 {
            let _ = ops.close(self.uvm_fd);
            self.uvm_fd = -1;
        }
    }
}

fn check_uvm_span(base: u64, length: u64) -> RmResult<()> {
    if base == 0 || length == 0 || base % PAGE != 0 || length % PAGE != 0 {
        return Err(RmError::Invalid(
            "UVM span must be non-zero and page aligned",
        ));
    }
    base.checked_add(length)
        .ok_or(RmError::Invalid("UVM span overflows the address space"))?;
    Ok(())
}

impl RmSession {
    fn uvm_ready(&self) -> bool {
        self.uvm.uvm_fd >= 0 && self.uvm.vaspace_registered
    }

    fn check_in_va(&mut self, base: u64, length: u64) -> RmResult<()> {
        check_uvm_span(base, length)?;
        if base < self.uvm.va_base || base > self.uvm.va_limit || length > self.uvm.va_limit - base
        {
            return Err(RmError::Invalid(
                "UVM span lies outside the registered GPU virtual address space",
            ));
        }
        Ok(())
    }

    fn uvm_status(&mut self, status: u32, op: &'static str) -> RmResult<()> {
        if status != NV_OK {
            self.failed = true;
            return Err(RmError::Status { op, status });
        }
        Ok(())
    }

    /// Open `/dev/nvidia-uvm` twice and run `UVM_INITIALIZE` +
    /// `UVM_MM_INITIALIZE` (the second descriptor carries the first as
    /// `uvmFd`).
    pub fn init_uvm(&mut self) -> RmResult<()> {
        self.check_alive()?;
        if self.uvm.uvm_fd >= 0 {
            return Err(RmError::Invalid(
                "UVM is already initialized on this session",
            ));
        }
        let uvm_fd = match self.ops.open(UVM_DEVICE_PATH, O_RDWR | O_CLOEXEC) {
            Ok(fd) => fd,
            Err(e) => return Err(super::rm::io_err("open uvm", e)),
        };
        self.uvm.uvm_fd = uvm_fd;

        let mut init = UvmInitializeParams::default();
        self.ioctl_checked(uvm_fd, UVM_INITIALIZE, &mut init, "uvm initialize")?;
        self.uvm_status(init.rm_status, "uvm initialize")?;

        let mm_fd = match self.ops.open(UVM_DEVICE_PATH, O_RDWR | O_CLOEXEC) {
            Ok(fd) => fd,
            Err(e) => {
                self.failed = true;
                return Err(super::rm::io_err("open uvm mm", e));
            }
        };
        self.uvm.uvm_mm_fd = mm_fd;
        let mut mm = UvmMmInitializeParams {
            uvm_fd,
            rm_status: 0,
        };
        self.ioctl_checked(mm_fd, UVM_MM_INITIALIZE, &mut mm, "uvm mm initialize")?;
        if mm.rm_status != NV_OK && mm.rm_status != NV_WARN_NOTHING_TO_DO {
            self.failed = true;
            return Err(RmError::Status {
                op: "uvm mm initialize",
                status: mm.rm_status,
            });
        }
        if mm.uvm_fd != uvm_fd {
            self.failed = true;
            return Err(RmError::Identity(
                "uvm mm initialize changed the uvm descriptor",
            ));
        }
        Ok(())
    }

    /// Query the GPU UUID through RM (`NV2080_CTRL_CMD_GPU_GET_GID_INFO`
    /// on the subdevice) and register the GPU with UVM.
    pub fn register_gpu(&mut self) -> RmResult<()> {
        self.check_alive()?;
        if self.uvm.uvm_fd < 0 {
            return Err(RmError::Invalid("UVM must be initialized first"));
        }
        if self.uvm.gpu_registered {
            return Err(RmError::Invalid("GPU is already registered with UVM"));
        }
        let h_subdevice = self
            .h_subdevice
            .ok_or(RmError::Invalid("subdevice must be allocated first"))?;
        let mut gid = Nv2080CtrlGpuGetGidInfoParams {
            index: 0,
            flags: NV2080_GPU_GET_GID_FLAGS_GPU_SHA1_BINARY,
            length: 16,
            data: [0; 256],
        };
        self.rm_control(
            h_subdevice,
            NV2080_CTRL_CMD_GPU_GET_GID_INFO,
            &mut gid,
            "gpu gid info",
        )?;
        if gid.index != 0
            || gid.flags != NV2080_GPU_GET_GID_FLAGS_GPU_SHA1_BINARY
            || gid.length != 16
        {
            self.failed = true;
            return Err(RmError::Identity(
                "GPU GID reply changed the request identity",
            ));
        }
        let mut gpu_uuid = [0u8; 16];
        gpu_uuid.copy_from_slice(&gid.data[..16]);
        if gpu_uuid == [0u8; 16] {
            self.failed = true;
            return Err(RmError::Device("RM returned an all-zero GPU UUID"));
        }

        let mut params = UvmRegisterGpuParams {
            gpu_uuid,
            rm_ctrl_fd: self.ctl_fd,
            h_client: self.h_client,
            ..UvmRegisterGpuParams::default()
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_REGISTER_GPU,
            &mut params,
            "uvm register gpu",
        )?;
        self.uvm_status(params.rm_status, "uvm register gpu")?;
        if params.gpu_uuid != gpu_uuid
            || params.rm_ctrl_fd != self.ctl_fd
            || params.h_client != self.h_client
        {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM register GPU reply changed the request identity",
            ));
        }
        self.uvm.gpu_uuid = Some(gpu_uuid);
        self.uvm.gpu_registered = true;
        Ok(())
    }

    /// Allocate an externally owned `FERMI_VASPACE_A` object under the
    /// device and record the GPU VA window RM reports: `[vaBase, vaSize)`
    /// (in the RM VASpace ABI, `vaSize` is the exclusive upper address of
    /// the window, not its length).
    pub fn alloc_vaspace(&mut self, h_vas: u32) -> RmResult<(u64, u64)> {
        self.check_alive()?;
        let h_device = self
            .h_device
            .ok_or(RmError::Invalid("device must be allocated first"))?;
        if h_vas == 0
            || h_vas == self.h_client
            || h_vas == h_device
            || Some(h_vas) == self.h_subdevice
        {
            return Err(RmError::Invalid(
                "vaspace handle must be distinct and non-zero",
            ));
        }
        if self.uvm.h_vas.is_some() {
            return Err(RmError::Invalid("vaspace is already allocated"));
        }
        let mut params = NvVaspaceAllocationParams {
            index: NV_VASPACE_ALLOCATION_INDEX_GPU_NEW,
            flags: NV_VASPACE_ALLOCATION_FLAGS_IS_EXTERNALLY_OWNED,
            ..NvVaspaceAllocationParams::default()
        };
        self.rm_alloc(
            self.h_client,
            h_device,
            h_vas,
            FERMI_VASPACE_A,
            &mut params,
            "alloc vaspace",
        )?;
        if params.va_size <= params.va_base
            || params.va_base % PAGE != 0
            || params.va_size % PAGE != 0
            || params.va_base.checked_add(params.va_size).is_none()
        {
            self.failed = true;
            return Err(RmError::Device("RM returned an invalid GPU VA window"));
        }
        self.uvm.h_vas = Some(h_vas);
        self.uvm.va_base = params.va_base;
        self.uvm.va_limit = params.va_size;
        Ok((params.va_base, params.va_size))
    }

    /// Register the allocated VASpace with UVM for the registered GPU.
    pub fn register_vaspace(&mut self) -> RmResult<()> {
        self.check_alive()?;
        if self.uvm.uvm_fd < 0 {
            return Err(RmError::Invalid("UVM must be initialized first"));
        }
        let gpu_uuid = self
            .uvm
            .gpu_uuid
            .ok_or(RmError::Invalid("GPU must be registered with UVM first"))?;
        let h_va_space = self
            .uvm
            .h_vas
            .ok_or(RmError::Invalid("vaspace must be allocated first"))?;
        if self.uvm.vaspace_registered {
            return Err(RmError::Invalid("VASpace is already registered with UVM"));
        }
        let mut params = UvmRegisterGpuVaspaceParams {
            gpu_uuid,
            rm_ctrl_fd: self.ctl_fd,
            h_client: self.h_client,
            h_va_space,
            rm_status: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_REGISTER_GPU_VASPACE,
            &mut params,
            "uvm register vaspace",
        )?;
        self.uvm_status(params.rm_status, "uvm register vaspace")?;
        if params.gpu_uuid != gpu_uuid
            || params.rm_ctrl_fd != self.ctl_fd
            || params.h_client != self.h_client
            || params.h_va_space != h_va_space
        {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM register VASpace reply changed the request identity",
            ));
        }
        self.uvm.vaspace_registered = true;
        Ok(())
    }

    /// `UVM_CREATE_EXTERNAL_RANGE` for `[base, base + length)` inside the
    /// registered GPU VA window.
    pub fn create_external_range(&mut self, base: u64, length: u64) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm_ready() {
            return Err(RmError::Invalid("UVM VASpace must be registered first"));
        }
        self.check_in_va(base, length)?;
        let mut params = UvmCreateExternalRangeParams {
            base,
            length,
            rm_status: 0,
            _pad0: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_CREATE_EXTERNAL_RANGE,
            &mut params,
            "uvm create external range",
        )?;
        self.uvm_status(params.rm_status, "uvm create external range")?;
        if params.base != base || params.length != length {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM external range reply changed the request identity",
            ));
        }
        Ok(())
    }

    /// Map an RM memory object at the external range `[base, base + length)`
    /// with the given `UvmGpuMappingType` (1 = read/write/atomic).
    pub fn map_external_allocation(
        &mut self,
        base: u64,
        length: u64,
        offset: u64,
        h_memory: u32,
        mapping_type: u32,
    ) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm_ready() {
            return Err(RmError::Invalid("UVM VASpace must be registered first"));
        }
        if !(UVM_MAPPING_TYPE_READ_WRITE_ATOMIC..=UVM_MAPPING_TYPE_READ_ONLY)
            .contains(&mapping_type)
        {
            return Err(RmError::Invalid(
                "UVM mapping type must be ReadWriteAtomic, ReadWrite or ReadOnly",
            ));
        }
        if offset != 0 {
            return Err(RmError::Invalid("UVM mapping offset must be zero"));
        }
        if h_memory == 0 {
            return Err(RmError::Invalid("UVM memory handle must be non-zero"));
        }
        self.check_in_va(base, length)?;
        let gpu_uuid = self
            .uvm
            .gpu_uuid
            .ok_or(RmError::Invalid("GPU must be registered with UVM first"))?;
        let mut params = Box::new(UvmMapExternalAllocationParams {
            base,
            length,
            offset,
            gpu_attributes_count: 1,
            rm_ctrl_fd: self.ctl_fd,
            h_client: self.h_client,
            h_memory,
            ..UvmMapExternalAllocationParams::default()
        });
        params.per_gpu_attributes[0] = UvmGpuMappingAttributes {
            gpu_uuid,
            gpu_mapping_type: mapping_type,
            ..UvmGpuMappingAttributes::default()
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_MAP_EXTERNAL_ALLOCATION,
            params.as_mut(),
            "uvm map external allocation",
        )?;
        self.uvm_status(params.rm_status, "uvm map external allocation")?;
        if params.base != base
            || params.length != length
            || params.offset != offset
            || params.gpu_attributes_count != 1
            || params.rm_ctrl_fd != self.ctl_fd
            || params.h_client != self.h_client
            || params.h_memory != h_memory
        {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM map external allocation reply changed the request identity",
            ));
        }
        let attrs = params.per_gpu_attributes[0];
        if attrs.gpu_uuid != gpu_uuid || attrs.gpu_mapping_type != mapping_type {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM map external allocation reply changed the GPU attributes",
            ));
        }
        Ok(())
    }

    /// Release the external range (and its mapping) at `base`.
    pub fn free_external_range(&mut self, base: u64) -> RmResult<()> {
        self.check_alive()?;
        if self.uvm.uvm_fd < 0 {
            return Err(RmError::Invalid("UVM is not initialized"));
        }
        if base == 0 || base % PAGE != 0 {
            return Err(RmError::Invalid(
                "UVM external range base must be page aligned",
            ));
        }
        let mut params = UvmFreeParams {
            base,
            rm_status: 0,
            _pad0: 0,
        };
        self.ioctl_checked(self.uvm.uvm_fd, UVM_FREE, &mut params, "uvm free")?;
        self.uvm_status(params.rm_status, "uvm free")?;
        if params.base != base {
            self.failed = true;
            return Err(RmError::Identity("UVM free reply changed the base address"));
        }
        Ok(())
    }

    /// Register a channel context region `[base, base + length)` with UVM
    /// (`UVM_REGISTER_CHANNEL`). The caller must already have allocated the
    /// channel object, and the span must lie inside the registered GPU VA
    /// window and not overlap any mapped allocation.
    pub fn register_channel(&mut self, base: u64, length: u64, h_channel: u32) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm_ready() {
            return Err(RmError::Invalid("UVM VASpace must be registered first"));
        }
        if h_channel == 0 {
            return Err(RmError::Invalid("channel handle must be non-zero"));
        }
        if self.uvm.channels.contains(&h_channel) {
            return Err(RmError::Invalid("channel is already registered with UVM"));
        }
        self.check_in_va(base, length)?;
        let gpu_uuid = self
            .uvm
            .gpu_uuid
            .ok_or(RmError::Invalid("GPU must be registered with UVM first"))?;
        let mut params = UvmRegisterChannelParams {
            gpu_uuid,
            rm_ctrl_fd: self.ctl_fd,
            h_client: self.h_client,
            h_channel,
            _pad0: 0,
            base,
            length,
            rm_status: 0,
            _pad1: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_REGISTER_CHANNEL,
            &mut params,
            "uvm register channel",
        )?;
        self.uvm_status(params.rm_status, "uvm register channel")?;
        if params.gpu_uuid != gpu_uuid
            || params.rm_ctrl_fd != self.ctl_fd
            || params.h_client != self.h_client
            || params.h_channel != h_channel
            || params.base != base
            || params.length != length
        {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM register channel reply changed the request identity",
            ));
        }
        self.uvm.channels.push(h_channel);
        Ok(())
    }

    /// `UVM_UNREGISTER_CHANNEL` for a channel registered on this session.
    pub fn unregister_channel(&mut self, h_channel: u32) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm.channels.contains(&h_channel) {
            return Err(RmError::Invalid("channel is not registered with UVM"));
        }
        let mut params = UvmUnregisterChannelParams {
            h_client: self.h_client,
            h_channel,
            rm_status: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_UNREGISTER_CHANNEL,
            &mut params,
            "uvm unregister channel",
        )?;
        self.uvm_status(params.rm_status, "uvm unregister channel")?;
        if params.h_client != self.h_client || params.h_channel != h_channel {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM unregister channel reply changed the request identity",
            ));
        }
        self.uvm.channels.retain(|&h| h != h_channel);
        Ok(())
    }

    /// `UVM_UNREGISTER_GPU_VASPACE` for the registered GPU/VASpace pair.
    pub fn unregister_vaspace(&mut self) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm.vaspace_registered {
            return Err(RmError::Invalid("VASpace is not registered with UVM"));
        }
        let gpu_uuid = self
            .uvm
            .gpu_uuid
            .ok_or(RmError::Invalid("GPU UUID is not known"))?;
        let mut params = UvmUnregisterGpuVaspaceParams {
            gpu_uuid,
            rm_status: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_UNREGISTER_GPU_VASPACE,
            &mut params,
            "uvm unregister vaspace",
        )?;
        self.uvm_status(params.rm_status, "uvm unregister vaspace")?;
        if params.gpu_uuid != gpu_uuid {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM unregister VASpace reply changed the GPU UUID",
            ));
        }
        self.uvm.vaspace_registered = false;
        Ok(())
    }

    /// `UVM_UNREGISTER_GPU` for the registered GPU.
    pub fn unregister_gpu(&mut self) -> RmResult<()> {
        self.check_alive()?;
        if !self.uvm.gpu_registered {
            return Err(RmError::Invalid("GPU is not registered with UVM"));
        }
        let gpu_uuid = self
            .uvm
            .gpu_uuid
            .ok_or(RmError::Invalid("GPU UUID is not known"))?;
        let mut params = UvmUnregisterGpuParams {
            gpu_uuid,
            rm_status: 0,
        };
        self.ioctl_checked(
            self.uvm.uvm_fd,
            UVM_UNREGISTER_GPU,
            &mut params,
            "uvm unregister gpu",
        )?;
        self.uvm_status(params.rm_status, "uvm unregister gpu")?;
        if params.gpu_uuid != gpu_uuid {
            self.failed = true;
            return Err(RmError::Identity(
                "UVM unregister GPU reply changed the GPU UUID",
            ));
        }
        self.uvm.gpu_registered = false;
        Ok(())
    }

    /// Tear down the UVM objects (VASpace registration, VASpace object,
    /// GPU registration) and close the UVM descriptors. All external
    /// ranges and RM allocations must already be released. Best effort:
    /// stops issuing ioctls after the first failure and always closes the
    /// UVM descriptors; a poisoned session skips the ioctls entirely.
    pub fn uvm_teardown(&mut self) {
        if !self.failed {
            while let Some(&h_channel) = self.uvm.channels.last() {
                if self.unregister_channel(h_channel).is_err() {
                    self.failed = true;
                    break;
                }
            }
            if !self.failed && self.uvm.vaspace_registered && self.unregister_vaspace().is_err() {
                self.failed = true;
            }
            if !self.failed && self.uvm.h_vas.is_some() {
                if let Some(h_device) = self.h_device {
                    let h_vas = self.uvm.h_vas.unwrap_or(0);
                    if self.free_object(self.h_client, h_device, h_vas).is_ok() {
                        self.uvm.h_vas = None;
                    } else {
                        self.failed = true;
                    }
                }
            }
            if !self.failed && self.uvm.gpu_registered {
                let _ = self.unregister_gpu();
            }
        }
        self.uvm.close_fds(self.ops.as_mut());
        self.uvm.gpu_uuid = None;
        self.uvm.h_vas = None;
        self.uvm.va_base = 0;
        self.uvm.va_limit = 0;
        self.uvm.gpu_registered = false;
        self.uvm.vaspace_registered = false;
        self.uvm.channels.clear();
    }

    /// GPU virtual address window `[va_base, va_limit)` reported by RM,
    /// once a VASpace has been allocated and registered with UVM.
    pub fn va_space(&self) -> Option<(u64, u64)> {
        if self.uvm.vaspace_registered {
            Some((self.uvm.va_base, self.uvm.va_limit))
        } else {
            None
        }
    }

    /// GPU UUID returned by RM and registered with UVM.
    pub fn gpu_uuid(&self) -> Option<[u8; 16]> {
        self.uvm.gpu_uuid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn uvm_struct_sizes_and_offsets_match_driver_620() {
        assert_eq!(size_of::<UvmInitializeParams>(), 16);
        assert_eq!(offset_of!(UvmInitializeParams, rm_status), 8);
        assert_eq!(size_of::<UvmMmInitializeParams>(), 8);
        assert_eq!(offset_of!(UvmMmInitializeParams, rm_status), 4);

        assert_eq!(size_of::<UvmRegisterGpuParams>(), 40);
        assert_eq!(offset_of!(UvmRegisterGpuParams, numa_enabled), 16);
        assert_eq!(offset_of!(UvmRegisterGpuParams, numa_node_id), 20);
        assert_eq!(offset_of!(UvmRegisterGpuParams, rm_ctrl_fd), 24);
        assert_eq!(offset_of!(UvmRegisterGpuParams, h_client), 28);
        assert_eq!(offset_of!(UvmRegisterGpuParams, h_smc_part_ref), 32);
        assert_eq!(offset_of!(UvmRegisterGpuParams, rm_status), 36);

        assert_eq!(size_of::<UvmUnregisterGpuParams>(), 20);
        assert_eq!(offset_of!(UvmUnregisterGpuParams, rm_status), 16);
        assert_eq!(size_of::<UvmRegisterGpuVaspaceParams>(), 32);
        assert_eq!(offset_of!(UvmRegisterGpuVaspaceParams, rm_ctrl_fd), 16);
        assert_eq!(offset_of!(UvmRegisterGpuVaspaceParams, h_client), 20);
        assert_eq!(offset_of!(UvmRegisterGpuVaspaceParams, h_va_space), 24);
        assert_eq!(offset_of!(UvmRegisterGpuVaspaceParams, rm_status), 28);
        assert_eq!(size_of::<UvmUnregisterGpuVaspaceParams>(), 20);
        assert_eq!(offset_of!(UvmUnregisterGpuVaspaceParams, rm_status), 16);

        assert_eq!(size_of::<UvmCreateExternalRangeParams>(), 24);
        assert_eq!(offset_of!(UvmCreateExternalRangeParams, length), 8);
        assert_eq!(offset_of!(UvmCreateExternalRangeParams, rm_status), 16);
        assert_eq!(size_of::<UvmFreeParams>(), 16);
        assert_eq!(offset_of!(UvmFreeParams, rm_status), 8);

        assert_eq!(size_of::<UvmGpuMappingAttributes>(), 36);
        assert_eq!(offset_of!(UvmGpuMappingAttributes, gpu_mapping_type), 16);
        assert_eq!(offset_of!(UvmGpuMappingAttributes, gpu_caching_type), 20);
        assert_eq!(offset_of!(UvmGpuMappingAttributes, gpu_format_type), 24);
        assert_eq!(offset_of!(UvmGpuMappingAttributes, gpu_element_bits), 28);
        assert_eq!(
            offset_of!(UvmGpuMappingAttributes, gpu_compression_type),
            32
        );

        assert_eq!(size_of::<UvmMapExternalAllocationParams>(), 9264);
        assert_eq!(
            offset_of!(UvmMapExternalAllocationParams, per_gpu_attributes),
            24
        );
        assert_eq!(
            offset_of!(UvmMapExternalAllocationParams, gpu_attributes_count),
            9240
        );
        assert_eq!(offset_of!(UvmMapExternalAllocationParams, rm_ctrl_fd), 9248);
        assert_eq!(offset_of!(UvmMapExternalAllocationParams, h_client), 9252);
        assert_eq!(offset_of!(UvmMapExternalAllocationParams, h_memory), 9256);
        assert_eq!(offset_of!(UvmMapExternalAllocationParams, rm_status), 9260);

        assert_eq!(size_of::<UvmRegisterChannelParams>(), 56);
        assert_eq!(offset_of!(UvmRegisterChannelParams, base), 32);
        assert_eq!(offset_of!(UvmRegisterChannelParams, length), 40);
        assert_eq!(offset_of!(UvmRegisterChannelParams, rm_status), 48);
        assert_eq!(size_of::<UvmUnregisterChannelParams>(), 12);

        assert_eq!(size_of::<NvVaspaceAllocationParams>(), 56);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, flags), 4);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, va_size), 8);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, va_start_internal), 16);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, va_limit_internal), 24);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, big_page_size), 32);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, va_base), 40);
        assert_eq!(offset_of!(NvVaspaceAllocationParams, pasid), 48);

        assert_eq!(size_of::<Nv2080CtrlGpuGetGidInfoParams>(), 268);
        assert_eq!(offset_of!(Nv2080CtrlGpuGetGidInfoParams, flags), 4);
        assert_eq!(offset_of!(Nv2080CtrlGpuGetGidInfoParams, length), 8);
        assert_eq!(offset_of!(Nv2080CtrlGpuGetGidInfoParams, data), 12);
    }
}
