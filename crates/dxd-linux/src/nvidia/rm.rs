//! Native NVIDIA Resource Manager (RM) transport and identity / memory
//! primitives.
//!
//! This is the first Rust layer of the NVIDIA backend: it speaks the RM
//! ioctl ABI of the open kernel modules (`/dev/nvidiactl`, `/dev/nvidia0`)
//! directly, without any userspace driver library. The wire structures
//! below are plain `#[repr(C)]` layouts for the NVIDIA UAPI structs; the
//! unit tests pin their sizes and field offsets to the values recorded on
//! the driver 620.85.02 / GB206 bring-up.
//!
//! Scope of this module:
//!
//!   * `RmOps` — the syscall seam (open/close/ioctl/mmap/munmap/fstat),
//!     with `LinuxRmOps` as the real implementation. Tests substitute a
//!     scripted in-memory mock.
//!   * `RmSession` — opens ctl/dev, verifies the card info against the
//!     expected PCI identity and device minor, registers the ctl fd with
//!     the device, and allocates the RM client, device and subdevice
//!     handle chain.
//!   * system-memory allocation (`NV_MEMORY_ALLOCATION_PARAMS`), CPU
//!     mapping (`NVOS33` + `mmap` materialization) and their teardown.
//!
//! Not here yet: UVM (GPU virtual address mapping), channels/QMD
//! submission and anything that touches the GPU engines. Those build on
//! this session in the next increments.

use std::ffi::CString;
use std::fmt;
use std::io;
use std::mem::size_of;
use std::os::raw::{c_char, c_int, c_ulong, c_void};

use super::uvm::UvmState;

/// `NV_OK` RM status.
pub const NV_OK: u32 = 0;
/// RM status returned when a device is already initialized elsewhere.
pub const NV_WARN_NOTHING_TO_DO: u32 = 0x10006;

/// ioctl request codes (x86_64 `_IOWR` encodings, driver 620.85.02).
pub const IOCTL_CARD_INFO: u64 = 0xc048_46c8;
pub const IOCTL_REGISTER_FD: u64 = 0xc004_46c9;
pub const IOCTL_RM_ALLOC_NVOS21: u64 = 0xc020_462b;
pub const IOCTL_RM_CONTROL: u64 = 0xc020_462a;
pub const IOCTL_RM_FREE: u64 = 0xc010_4629;
pub const IOCTL_RM_MAP_MEMORY_FD: u64 = 0xc038_464e;
pub const IOCTL_RM_UNMAP_MEMORY: u64 = 0xc020_464f;

/// RM object classes and constants used by the identity / memory path.
pub const NV01_ROOT_CLIENT: u32 = 0x41;
pub const NV01_DEVICE_0: u32 = 0x80;
pub const NV20_SUBDEVICE_0: u32 = 0x2080;
pub const NV01_MEMORY_SYSTEM: u32 = 0x3e;
pub const NV_DEVICE_ALLOCATION_VAMODE_OPTIONAL_MULTIPLE_VASPACES: u32 = 0x0;
pub const NV_DEVICE_ALLOCATION_VAMODE_MULTIPLE_VASPACES: u32 = 0x2;

const NVOS32_TYPE_IMAGE: u32 = 0x0;
const NVOS32_ALLOC_FLAGS_MAP_NOT_REQUIRED: u32 = 0x8000;
const NVOS32_ALLOC_FLAGS_ALIGNMENT_FORCE: u32 = 0x100;
const NVOS32_ALLOC_FLAGS_IGNORE_BANK_PLACEMENT: u32 = 0x40;
const NVOS32_ALLOC_FLAGS_PERSISTENT_VIDMEM: u32 = 0x20;
const NVOS32_ATTR_LOCATION_PCI: u32 = 0x1;
const NVOS32_ATTR_LOCATION_SHIFT: u32 = 25;
const NVOS32_ATTR_LOCATION_MASK: u32 = 0x3;
const NVOS32_ATTR_PHYSICALITY_DEFAULT: u32 = 0x0;
const NVOS32_ATTR_PHYSICALITY_SHIFT: u32 = 27;
const NVOS32_ATTR_PHYSICALITY_MASK: u32 = 0x3;
const NVOS32_ATTR2_GPU_CACHEABLE_DEFAULT: u32 = 0x0;
const NVOS32_ATTR2_GPU_CACHEABLE_SHIFT: u32 = 2;
const NVOS32_ATTR2_GPU_CACHEABLE_MASK: u32 = 0x3;
const NVOS32_ATTR2_ZBC_DEFAULT: u32 = 0x0;
const NVOS32_ATTR2_ZBC_SHIFT: u32 = 0;
const NVOS32_ATTR2_ZBC_MASK: u32 = 0x3;
const NV_MMU_PTE_KIND_GENERIC_MEMORY: u32 = 0x6;

const NVOS33_FLAGS_MAP_FIXED_ENABLE: u32 = 0x1;
const NVOS33_FLAGS_MAP_FIXED_SHIFT: u32 = 18;
const NVOS33_FLAGS_ACCESS_SHIFT: u32 = 0;
const NVOS33_FLAGS_ACCESS_READ_WRITE: u32 = 0x0;

/// Linux x86_64 page and mmap constants (asm-generic/mman{,-common}.h).
pub const PAGE: u64 = 4096;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 0x01;
const MAP_PRIVATE: c_int = 0x02;
const MAP_ANONYMOUS: c_int = 0x20;
const MAP_FIXED: c_int = 0x10;
const MAP_NORESERVE: c_int = 0x4000;
const MAP_FIXED_NOREPLACE: c_int = 0x100000;

pub(crate) const O_RDWR: c_int = 0x2;
pub(crate) const O_CLOEXEC: c_int = 0x80000;

const NVIDIA_CHRDEV_MAJOR: u32 = 195;

#[derive(Debug)]
pub enum RmError {
    Io { op: &'static str, source: io::Error },
    Ioctl { op: &'static str, rc: i32 },
    Status { op: &'static str, status: u32 },
    Invalid(&'static str),
    Identity(&'static str),
    Device(&'static str),
}

impl fmt::Display for RmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RmError::Io { op, source } => write!(f, "{op}: {source}"),
            RmError::Ioctl { op, rc } => write!(f, "{op}: ioctl returned {rc}"),
            RmError::Status { op, status } => {
                write!(f, "{op}: RM status 0x{status:x}")
            }
            RmError::Invalid(what) => write!(f, "invalid request: {what}"),
            RmError::Identity(what) => write!(f, "identity check failed: {what}"),
            RmError::Device(what) => write!(f, "device check failed: {what}"),
        }
    }
}

impl std::error::Error for RmError {}

pub type RmResult<T> = Result<T, RmError>;

pub(crate) fn io_err(op: &'static str, source: io::Error) -> RmError {
    RmError::Io { op, source }
}

/// Syscall seam for the RM layer. The real implementation is
/// [`LinuxRmOps`]; tests script a mock.
pub trait RmOps: Send {
    fn open(&mut self, path: &str, flags: i32) -> io::Result<i32>;
    fn close(&mut self, fd: i32) -> io::Result<()>;
    /// Issue one ioctl. If `indirect` is given, the pointer field at
    /// `offset` bytes into `data` is set to the address of the auxiliary
    /// buffer before the call.
    fn ioctl(
        &mut self,
        fd: i32,
        request: u64,
        data: &mut [u8],
        indirect: Option<(usize, &mut [u8])>,
    ) -> io::Result<i32>;
    fn mmap(
        &mut self,
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> io::Result<*mut u8>;
    fn munmap(&mut self, addr: *mut u8, len: usize) -> io::Result<()>;
    /// Return `(major, minor)` of the character device behind `fd`.
    fn device_numbers(&mut self, fd: i32) -> io::Result<(u32, u32)>;
}

/// Real syscalls. Only constructed on Linux in production; it still
/// compiles on other Unix hosts so the workspace tests build.
pub struct LinuxRmOps;

impl RmOps for LinuxRmOps {
    fn open(&mut self, path: &str, flags: i32) -> io::Result<i32> {
        let c_path = CString::new(path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `c_path` is a valid NUL-terminated string for the call.
        let fd = unsafe { libc::open(c_path.as_ptr() as *const c_char, flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    }

    fn close(&mut self, fd: i32) -> io::Result<()> {
        // SAFETY: closing a descriptor owned by this session.
        if unsafe { libc::close(fd) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn ioctl(
        &mut self,
        fd: i32,
        request: u64,
        data: &mut [u8],
        indirect: Option<(usize, &mut [u8])>,
    ) -> io::Result<i32> {
        if let Some((offset, aux)) = indirect {
            if offset.checked_add(8).is_none_or(|end| end > data.len()) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let ptr = aux.as_mut_ptr() as u64;
            data[offset..offset + 8].copy_from_slice(&ptr.to_le_bytes());
        }
        // SAFETY: `data` is a live, writable buffer of the ioctl's size.
        // Request encoding differs across libc targets (u64 on glibc, i32 on
        // bionic), so `as _` selects the target's ioctl request type.
        let rc = unsafe { libc::ioctl(fd, request as _, data.as_mut_ptr()) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(rc)
        }
    }

    fn mmap(
        &mut self,
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> io::Result<*mut u8> {
        // SAFETY: arguments are passed through to mmap unchanged; callers
        // own the address range they reserve or map over.
        let result = unsafe {
            libc::mmap(
                addr as *mut c_void,
                len,
                prot,
                flags,
                fd,
                offset as libc::off_t,
            )
        };
        if result == libc::MAP_FAILED {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as *mut u8)
        }
    }

    fn munmap(&mut self, addr: *mut u8, len: usize) -> io::Result<()> {
        // SAFETY: releasing a mapping created by this session.
        if unsafe { libc::munmap(addr as *mut c_void, len) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn device_numbers(&mut self, fd: i32) -> io::Result<(u32, u32)> {
        // SAFETY: `stat` is a plain old data output buffer.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and writable stat buffer.
        if unsafe { libc::fstat(fd, &mut stat) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let rdev = stat.st_rdev as u64;
        // Linux new_encode_dev / major() / minor().
        let major = ((rdev >> 8) & 0xfff) as u32 | (((rdev >> 32) & !0xfff) as u32);
        let minor = ((rdev & 0xff) as u32) | (((rdev >> 12) & !0xff) as u32);
        Ok((major, minor))
    }
}

// ---------------------------------------------------------------------------
// Wire structures (NVIDIA UAPI, driver 620.85.02 layouts)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PciInfo {
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    _pad0: u8,
    pub vendor_id: u16,
    pub device_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CardInfo {
    pub valid: u8,
    _pad0: [u8; 3],
    pub pci_info: PciInfo,
    pub gpu_id: u32,
    pub interrupt_line: u16,
    _pad1: u16,
    pub reg_address: u64,
    pub reg_size: u64,
    pub fb_address: u64,
    pub fb_size: u64,
    pub minor_number: u32,
    pub dev_name: [u8; 10],
    _pad2: [u8; 2],
}

impl Default for CardInfo {
    fn default() -> Self {
        Self {
            valid: 0,
            _pad0: [0; 3],
            pci_info: PciInfo::default(),
            gpu_id: 0,
            interrupt_line: 0,
            _pad1: 0,
            reg_address: 0,
            reg_size: 0,
            fb_address: 0,
            fb_size: 0,
            minor_number: 0,
            dev_name: [0; 10],
            _pad2: [0; 2],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RegisterFd {
    ctl_fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nvos00 {
    h_root: u32,
    h_object_parent: u32,
    h_object_old: u32,
    status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Nvos21 {
    h_root: u32,
    h_object_parent: u32,
    h_object_new: u32,
    h_class: u32,
    p_alloc_parms: u64,
    params_size: u32,
    status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Nvos54 {
    pub h_client: u32,
    pub h_object: u32,
    pub cmd: u32,
    pub flags: u32,
    pub params: u64,
    pub params_size: u32,
    pub status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nvos33 {
    h_client: u32,
    h_device: u32,
    h_memory: u32,
    _pad0: u32,
    offset: u64,
    length: u64,
    p_linear_address: u64,
    status: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nvos33WithFd {
    params: Nvos33,
    fd: i32,
    _pad0: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nvos34 {
    h_client: u32,
    h_device: u32,
    h_memory: u32,
    _pad0: u32,
    p_linear_address: u64,
    status: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Nv0000AllocParams {
    h_client: u32,
    process_id: u32,
    process_name: [u8; 100],
    _pad0: u32,
    p_os_pid_info: u64,
}

impl Default for Nv0000AllocParams {
    fn default() -> Self {
        Self {
            h_client: 0,
            process_id: 0,
            process_name: [0; 100],
            _pad0: 0,
            p_os_pid_info: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nv0080AllocParams {
    device_id: u32,
    h_client_share: u32,
    h_target_client: u32,
    h_target_device: u32,
    flags: u32,
    _pad0: u32,
    va_space_size: u64,
    va_start_internal: u64,
    va_limit_internal: u64,
    va_mode: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Nv2080AllocParams {
    sub_device_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct NvMemoryAllocationParams {
    owner: u32,
    r#type: u32,
    flags: u32,
    width: u32,
    height: u32,
    pitch: i32,
    attr: u32,
    attr2: u32,
    format: u32,
    compr_covg: u32,
    zcull_covg: u32,
    _pad0: u32,
    range_lo: u64,
    range_hi: u64,
    size: u64,
    alignment: u64,
    offset: u64,
    limit: u64,
    address: u64,
    ctag_offset: u32,
    h_va_space: u32,
    internalflags: u32,
    tag: u32,
    numa_node: i32,
    _pad1: u32,
}

/// Wire view of an RM ioctl buffer.
fn as_bytes_mut<T>(value: &mut T) -> &mut [u8] {
    // SAFETY: T is a plain-old-data `#[repr(C)]` struct with no padding
    // invariants relied upon by Rust; any bit pattern is valid for &mut [u8].
    unsafe { std::slice::from_raw_parts_mut(value as *mut T as *mut u8, size_of::<T>()) }
}

fn field_set(value: u32, shift: u32, mask: u32) -> RmResult<u32> {
    if value & !mask != 0 {
        return Err(RmError::Invalid("bitfield value exceeds mask"));
    }
    Ok(value << shift)
}

fn field_value(word: u32, shift: u32, mask: u32) -> u32 {
    (word >> shift) & mask
}

/// Verified card identity returned by `NV_ESC_CARD_INFO`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardId {
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub gpu_id: u32,
    pub minor: u32,
    pub fb_address: u64,
    pub fb_size: u64,
}

/// Result of an `NV_MEMORY_ALLOCATION_PARAMS` allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryAllocation {
    pub handle: u32,
    pub size: u64,
    pub location: u32,
    pub format: u32,
}

/// Result of a successful [`RmSession::map_cpu`]: the per-mapping
/// descriptor to close on unmap and the linear address RM reports for the
/// mapping (the address `NVOS34` must acknowledge; on driver 620 RM may
/// normalize it away from the requested base).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappedCpu {
    pub fd: i32,
    pub address: u64,
}

/// One RM session: ctl/dev descriptors plus the client/device/subdevice
/// handle chain. All state transitions follow the no-retry discipline:
/// once an ioctl fails after the driver may have acted, the session is
/// poisoned and refuses further calls.
pub struct RmSession {
    pub(crate) ops: Box<dyn RmOps>,
    ctl_path: String,
    dev_path: String,
    pub(crate) ctl_fd: i32,
    dev_fd: i32,
    pub(crate) h_client: u32,
    pub(crate) h_device: Option<u32>,
    pub(crate) h_subdevice: Option<u32>,
    card: CardId,
    pub(crate) failed: bool,
    pub(crate) uvm: UvmState,
}

impl Drop for RmSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl RmSession {
    /// Open `/dev/nvidiactl` and `/dev/nvidiaN`, query card info, verify
    /// the PCI identity + device minor, register the ctl fd with the
    /// device and allocate the RM client handle.
    pub fn open(
        mut ops: Box<dyn RmOps>,
        ctl_path: &str,
        dev_path: &str,
        expected_vendor: u16,
        expected_device: Option<u16>,
    ) -> RmResult<Self> {
        let ctl_fd = ops
            .open(ctl_path, O_RDWR | O_CLOEXEC)
            .map_err(|e| io_err("open ctl", e))?;
        let dev_fd = match ops.open(dev_path, O_RDWR | O_CLOEXEC) {
            Ok(fd) => fd,
            Err(e) => {
                let _ = ops.close(ctl_fd);
                return Err(io_err("open dev", e));
            }
        };
        let mut session = Self {
            ops,
            ctl_path: ctl_path.to_string(),
            dev_path: dev_path.to_string(),
            ctl_fd,
            dev_fd,
            h_client: 0,
            h_device: None,
            h_subdevice: None,
            card: CardId {
                domain: 0,
                bus: 0,
                slot: 0,
                function: 0,
                vendor_id: 0,
                device_id: 0,
                gpu_id: 0,
                minor: 0,
                fb_address: 0,
                fb_size: 0,
            },
            failed: false,
            uvm: UvmState::new(),
        };
        if let Err(error) = session.identify(expected_vendor, expected_device) {
            session.teardown();
            return Err(error);
        }
        Ok(session)
    }

    fn identify(&mut self, expected_vendor: u16, expected_device: Option<u16>) -> RmResult<()> {
        let mut info = CardInfo::default();
        let rc = self.ioctl_value(self.ctl_fd, IOCTL_CARD_INFO, &mut info, None, "card info")?;
        if rc != 0 {
            return Err(RmError::Ioctl { op: "card info", rc });
        }
        if info.valid != 1 {
            return Err(RmError::Device("card info marked invalid"));
        }
        let pci = info.pci_info;
        if pci.vendor_id != expected_vendor {
            return Err(RmError::Device("PCI vendor mismatch"));
        }
        if let Some(device) = expected_device
            && pci.device_id != device
        {
            return Err(RmError::Device("PCI device mismatch"));
        }
        let (major, minor) = self
            .ops
            .device_numbers(self.dev_fd)
            .map_err(|e| io_err("fstat dev", e))?;
        if major != NVIDIA_CHRDEV_MAJOR || minor != info.minor_number {
            return Err(RmError::Device("device minor does not match card info"));
        }
        self.card = CardId {
            domain: pci.domain,
            bus: pci.bus,
            slot: pci.slot,
            function: pci.function,
            vendor_id: pci.vendor_id,
            device_id: pci.device_id,
            gpu_id: info.gpu_id,
            minor: info.minor_number,
            fb_address: info.fb_address,
            fb_size: info.fb_size,
        };

        let mut reg = RegisterFd {
            ctl_fd: self.ctl_fd,
        };
        let rc = self.ioctl_value(self.dev_fd, IOCTL_REGISTER_FD, &mut reg, None, "register fd")?;
        if rc != 0 {
            return Err(RmError::Ioctl {
                op: "register fd",
                rc,
            });
        }

        // Client allocation: RM picks the handle (hObjectNew = 0 on entry).
        let mut params = Nv0000AllocParams::default();
        let reply = self.rm_alloc(0, 0, 0, NV01_ROOT_CLIENT, &mut params, "alloc client")?;
        if reply.h_object_new == 0 {
            return Err(RmError::Device("RM returned a null client handle"));
        }
        self.h_client = reply.h_object_new;
        Ok(())
    }

    pub fn card(&self) -> CardId {
        self.card
    }

    pub fn client_handle(&self) -> u32 {
        self.h_client
    }

    pub fn device_handle(&self) -> Option<u32> {
        self.h_device
    }

    pub fn subdevice_handle(&self) -> Option<u32> {
        self.h_subdevice
    }

    pub fn ctl_fd(&self) -> i32 {
        self.ctl_fd
    }

    pub fn dev_fd(&self) -> i32 {
        self.dev_fd
    }

    /// Allocate the `NV01_DEVICE_0` object under the client.
    pub fn alloc_device(
        &mut self,
        h_device: u32,
        device_id: u32,
        multiple_vaspaces: bool,
    ) -> RmResult<()> {
        self.check_alive()?;
        if h_device == 0 || h_device == self.h_client {
            return Err(RmError::Invalid("device handle must be distinct and non-zero"));
        }
        let mut params = Nv0080AllocParams {
            device_id,
            va_mode: if multiple_vaspaces {
                NV_DEVICE_ALLOCATION_VAMODE_MULTIPLE_VASPACES
            } else {
                NV_DEVICE_ALLOCATION_VAMODE_OPTIONAL_MULTIPLE_VASPACES
            },
            ..Nv0080AllocParams::default()
        };
        let h_root = self.h_client;
        self.rm_alloc(
            h_root,
            h_root,
            h_device,
            NV01_DEVICE_0,
            &mut params,
            "alloc device",
        )?;
        self.h_device = Some(h_device);
        Ok(())
    }

    /// Allocate the `NV20_SUBDEVICE_0` object under the device.
    pub fn alloc_subdevice(&mut self, h_subdevice: u32, subdevice_id: u32) -> RmResult<()> {
        self.check_alive()?;
        let h_device = self
            .h_device
            .ok_or(RmError::Invalid("device must be allocated first"))?;
        if h_subdevice == 0 || h_subdevice == h_device {
            return Err(RmError::Invalid("subdevice handle must be distinct and non-zero"));
        }
        let mut params = Nv2080AllocParams {
            sub_device_id: subdevice_id,
        };
        self.rm_alloc(
            self.h_client,
            h_device,
            h_subdevice,
            NV20_SUBDEVICE_0,
            &mut params,
            "alloc subdevice",
        )?;
        self.h_subdevice = Some(h_subdevice);
        Ok(())
    }

    /// Allocate page-aligned system memory for the device.
    pub fn alloc_memory(
        &mut self,
        h_device: u32,
        h_memory: u32,
        size: u64,
        vidmem_hints: bool,
    ) -> RmResult<MemoryAllocation> {
        self.check_alive()?;
        if h_memory == 0 || h_memory == self.h_client || h_memory == h_device {
            return Err(RmError::Invalid("memory handle must be distinct and non-zero"));
        }
        if size == 0 || size % PAGE != 0 {
            return Err(RmError::Invalid("memory size must be a non-zero multiple of 4096"));
        }
        let mut params = memory_params(self.h_client, size, vidmem_hints)?;
        let h_root = self.h_client;
        self.rm_alloc(
            h_root,
            h_device,
            h_memory,
            NV01_MEMORY_SYSTEM,
            &mut params,
            "alloc memory",
        )?;
        let location = field_value(params.attr, NVOS32_ATTR_LOCATION_SHIFT, NVOS32_ATTR_LOCATION_MASK);
        if params.size < size {
            return Err(RmError::Device("RM returned a short memory allocation"));
        }
        if params.size % PAGE != 0 {
            return Err(RmError::Device("RM returned an unaligned memory size"));
        }
        if location != NVOS32_ATTR_LOCATION_PCI {
            return Err(RmError::Device("RM allocated memory outside the PCI location"));
        }
        if params.format != NV_MMU_PTE_KIND_GENERIC_MEMORY {
            return Err(RmError::Device("RM returned an unexpected PTE kind"));
        }
        Ok(MemoryAllocation {
            handle: h_memory,
            size: params.size,
            location,
            format: params.format,
        })
    }

    /// Reserve the anonymous `PROT_NONE` range that a subsequent
    /// `NVOS33` fixed mapping must land on.
    pub fn reserve(&mut self, base: u64, length: u64) -> RmResult<()> {
        self.check_alive()?;
        check_span(base, length)?;
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE | MAP_NORESERVE;
        let addr = self
            .ops
            .mmap(base as *mut u8, length as usize, 0, flags, -1, 0)
            .map_err(|e| io_err("reserve mmap", e))?;
        if addr as u64 != base {
            let _ = self.ops.munmap(addr, length as usize);
            return Err(RmError::Device("reservation returned another address"));
        }
        Ok(())
    }

    /// Ask RM to map `h_memory` at `base` (fixed, read-write) and
    /// materialize the mapping over the reserved range. Follows the
    /// proven per-mapping descriptor protocol: each mapping opens a
    /// fresh `/dev/nvidiactl` descriptor, passes it in the `NVOS33`
    /// wrapper and uses it for the fixed `mmap`; the returned descriptor
    /// must be handed back to [`Self::unmap_cpu`].
    pub fn map_cpu(
        &mut self,
        h_device: u32,
        h_memory: u32,
        base: u64,
        length: u64,
    ) -> RmResult<MappedCpu> {
        self.map_cpu_on(self.ctl_path.clone(), h_device, h_memory, base, length)
    }

    /// Like [`Self::map_cpu`], but opens the per-mapping descriptor on the
    /// `/dev/nvidiaN` card node. The proven channel profile maps the
    /// `TURING_USERMODE_A` object through the device node (regular memory
    /// objects use the control node via [`Self::map_cpu`]).
    pub fn map_cpu_dev(
        &mut self,
        h_device: u32,
        h_memory: u32,
        base: u64,
        length: u64,
    ) -> RmResult<MappedCpu> {
        self.map_cpu_on(self.dev_path.clone(), h_device, h_memory, base, length)
    }

    fn map_cpu_on(
        &mut self,
        path: String,
        h_device: u32,
        h_memory: u32,
        base: u64,
        length: u64,
    ) -> RmResult<MappedCpu> {
        self.check_alive()?;
        check_span(base, length)?;
        let map_fd = self
            .ops
            .open(&path, O_RDWR | O_CLOEXEC)
            .map_err(|e| io_err("open mapping fd", e))?;
        let result = self.map_cpu_with_fd(map_fd, h_device, h_memory, base, length);
        if result.is_err() {
            let _ = self.ops.close(map_fd);
        }
        result.map(|address| MappedCpu {
            fd: map_fd,
            address,
        })
    }

    fn map_cpu_with_fd(
        &mut self,
        map_fd: i32,
        h_device: u32,
        h_memory: u32,
        base: u64,
        length: u64,
    ) -> RmResult<u64> {
        let flags = field_set(NVOS33_FLAGS_MAP_FIXED_ENABLE, NVOS33_FLAGS_MAP_FIXED_SHIFT, 1)?
            | (NVOS33_FLAGS_ACCESS_READ_WRITE << NVOS33_FLAGS_ACCESS_SHIFT);
        let mut params = Nvos33WithFd {
            params: Nvos33 {
                h_client: self.h_client,
                h_device,
                h_memory,
                _pad0: 0,
                offset: 0,
                length,
                p_linear_address: base,
                status: 0,
                flags,
            },
            fd: map_fd,
            _pad0: 0,
        };
        let rc = self.ioctl_value(
            self.ctl_fd,
            IOCTL_RM_MAP_MEMORY_FD,
            &mut params,
            None,
            "map memory",
        )?;
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl {
                op: "map memory",
                rc,
            });
        }
        if params.params.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op: "map memory",
                status: params.params.status,
            });
        }
        let inner = params.params;
        if params.fd != map_fd
            || inner.h_client != self.h_client
            || inner.h_device != h_device
            || inner.h_memory != h_memory
            || inner.offset != 0
            || inner.length != length
        {
            self.failed = true;
            return Err(RmError::Identity("RM map reply changed the request identity"));
        }
        // The M1 mapping protocol leaves the actual mapping to this step:
        // overwrite the reservation with the mapping descriptor's shared
        // mapping.
        let addr = self
            .ops
            .mmap(
                base as *mut u8,
                length as usize,
                PROT_READ | PROT_WRITE,
                MAP_SHARED | MAP_FIXED,
                map_fd,
                0,
            )
            .map_err(|e| io_err("materialize mmap", e))?;
        if addr as u64 != base {
            self.failed = true;
            return Err(RmError::Device("materialize returned another address"));
        }
        Ok(inner.p_linear_address)
    }

    /// Unmap a CPU mapping through RM (`NVOS34`) and close the
    /// per-mapping descriptor returned by [`Self::map_cpu`].
    pub fn unmap_cpu(
        &mut self,
        h_device: u32,
        h_memory: u32,
        address: u64,
        map_fd: i32,
    ) -> RmResult<()> {
        self.check_alive()?;
        let mut params = Nvos34 {
            h_client: self.h_client,
            h_device,
            h_memory,
            _pad0: 0,
            p_linear_address: address,
            status: 0,
            flags: 0,
        };
        let rc = self.ioctl_value(
            self.ctl_fd,
            IOCTL_RM_UNMAP_MEMORY,
            &mut params,
            None,
            "unmap memory",
        )?;
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl {
                op: "unmap memory",
                rc,
            });
        }
        if params.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op: "unmap memory",
                status: params.status,
            });
        }
        if params.p_linear_address != address {
            self.failed = true;
            return Err(RmError::Identity("unmap reply changed the address"));
        }
        self.ops.close(map_fd).map_err(|e| io_err("close mapping fd", e))?;
        Ok(())
    }

    /// Release a reservation / mapping created by [`Self::reserve`] or
    /// [`Self::map_cpu`].
    pub fn release(&mut self, base: u64, length: u64) -> RmResult<()> {
        self.check_alive()?;
        check_span(base, length)?;
        self.ops
            .munmap(base as *mut u8, length as usize)
            .map_err(|e| io_err("release munmap", e))
    }

    /// Free an RM object previously allocated with handle `h_object`.
    pub fn free_object(
        &mut self,
        h_root: u32,
        h_parent: u32,
        h_object: u32,
    ) -> RmResult<()> {
        self.check_alive()?;
        let mut params = Nvos00 {
            h_root,
            h_object_parent: h_parent,
            h_object_old: h_object,
            status: 0,
        };
        let rc = self.ioctl_value(self.ctl_fd, IOCTL_RM_FREE, &mut params, None, "free object")?;
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl {
                op: "free object",
                rc,
            });
        }
        if params.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op: "free object",
                status: params.status,
            });
        }
        Ok(())
    }

    /// Minimal teardown used on open failure and in `Drop`: close the
    /// UVM descriptors and then the RM descriptors.
    fn teardown(&mut self) {
        self.uvm.close_fds(self.ops.as_mut());
        if self.dev_fd >= 0 {
            let _ = self.ops.close(self.dev_fd);
            self.dev_fd = -1;
        }
        if self.ctl_fd >= 0 {
            let _ = self.ops.close(self.ctl_fd);
            self.ctl_fd = -1;
        }
    }

    pub(crate) fn check_alive(&self) -> RmResult<()> {
        if self.failed {
            Err(RmError::Device("RM session is poisoned by an earlier failed ioctl"))
        } else {
            Ok(())
        }
    }

    fn ioctl_value<T>(
        &mut self,
        fd: i32,
        request: u64,
        value: &mut T,
        indirect: Option<(usize, &mut [u8])>,
        op: &'static str,
    ) -> RmResult<i32> {
        let data = as_bytes_mut(value);
        self.ops
            .ioctl(fd, request, data, indirect)
            .map_err(|e| io_err(op, e))
    }

    /// Issue one direct ioctl and poison the session on either a syscall
    /// error or a non-zero return code.
    pub(crate) fn ioctl_checked<T>(
        &mut self,
        fd: i32,
        request: u64,
        value: &mut T,
        op: &'static str,
    ) -> RmResult<()> {
        let rc = match self.ioctl_value(fd, request, value, None, op) {
            Ok(rc) => rc,
            Err(error) => {
                self.failed = true;
                return Err(error);
            }
        };
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl { op, rc });
        }
        Ok(())
    }

    /// Issue an `NVOS54` RM control call with an indirect parameter block.
    pub(crate) fn rm_control<T>(
        &mut self,
        h_object: u32,
        cmd: u32,
        params: &mut T,
        op: &'static str,
    ) -> RmResult<()> {
        self.check_alive()?;
        let params_size = size_of::<T>() as u32;
        if params_size == 0 || params_size >= 16384 {
            return Err(RmError::Invalid("control parameter block has invalid size"));
        }
        let mut envelope = Nvos54 {
            h_client: self.h_client,
            h_object,
            cmd,
            flags: 0,
            params: 0,
            params_size,
            status: 0,
        };
        let ptr_offset = std::mem::offset_of!(Nvos54, params);
        let rc = {
            let data = as_bytes_mut(&mut envelope);
            let aux = as_bytes_mut(params);
            match self.ops.ioctl(
                self.ctl_fd,
                IOCTL_RM_CONTROL,
                data,
                Some((ptr_offset, aux)),
            ) {
                Ok(rc) => rc,
                Err(e) => {
                    self.failed = true;
                    return Err(io_err(op, e));
                }
            }
        };
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl { op, rc });
        }
        if envelope.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op,
                status: envelope.status,
            });
        }
        if envelope.h_client != self.h_client
            || envelope.h_object != h_object
            || envelope.cmd != cmd
            || envelope.flags != 0
            || envelope.params_size != params_size
        {
            self.failed = true;
            return Err(RmError::Identity("RM control reply changed the request identity"));
        }
        Ok(())
    }

    /// Issue an `NVOS21` allocation with no parameter block (`paramsSize`
    /// and `pAllocParms` zero). Used by classes such as `TURING_USERMODE_A`
    /// that take no allocation parameters.
    pub(crate) fn rm_alloc_empty(
        &mut self,
        h_root: u32,
        h_parent: u32,
        h_new: u32,
        h_class: u32,
        op: &'static str,
    ) -> RmResult<Nvos21> {
        self.check_alive()?;
        let mut envelope = Nvos21 {
            h_root,
            h_object_parent: h_parent,
            h_object_new: h_new,
            h_class,
            p_alloc_parms: 0,
            params_size: 0,
            status: 0,
        };
        self.ioctl_checked(self.ctl_fd, IOCTL_RM_ALLOC_NVOS21, &mut envelope, op)?;
        if envelope.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op,
                status: envelope.status,
            });
        }
        if envelope.h_root != h_root
            || envelope.h_object_parent != h_parent
            || envelope.h_class != h_class
            || envelope.params_size != 0
            || envelope.p_alloc_parms != 0
        {
            self.failed = true;
            return Err(RmError::Identity("RM alloc reply changed the request identity"));
        }
        if h_new != 0 && envelope.h_object_new != h_new {
            self.failed = true;
            return Err(RmError::Identity("RM alloc reply returned another handle"));
        }
        Ok(envelope)
    }

    pub(crate) fn rm_alloc<T>(
        &mut self,
        h_root: u32,
        h_parent: u32,
        h_new: u32,
        h_class: u32,
        params: &mut T,
        op: &'static str,
    ) -> RmResult<Nvos21> {
        self.check_alive()?;
        let params_size = size_of::<T>() as u32;
        if params_size >= 16384 {
            return Err(RmError::Invalid("allocation parameter block is too large"));
        }
        let params = as_bytes_mut(params);
        let mut envelope = Nvos21 {
            h_root,
            h_object_parent: h_parent,
            h_object_new: h_new,
            h_class,
            p_alloc_parms: 0,
            params_size,
            status: 0,
        };
        let ptr_offset = std::mem::offset_of!(Nvos21, p_alloc_parms);
        let rc = {
            let data = as_bytes_mut(&mut envelope);
            let result = self.ops.ioctl(
                self.ctl_fd,
                IOCTL_RM_ALLOC_NVOS21,
                data,
                Some((ptr_offset, params)),
            );
            match result {
                Ok(rc) => rc,
                Err(e) => {
                    self.failed = true;
                    return Err(io_err(op, e));
                }
            }
        };
        if rc != 0 {
            self.failed = true;
            return Err(RmError::Ioctl { op, rc });
        }
        if envelope.status != NV_OK {
            self.failed = true;
            return Err(RmError::Status {
                op,
                status: envelope.status,
            });
        }
        if envelope.h_root != h_root
            || envelope.h_object_parent != h_parent
            || envelope.h_class != h_class
            || envelope.params_size != params_size
        {
            self.failed = true;
            return Err(RmError::Identity("RM alloc reply changed the request identity"));
        }
        if h_new != 0 && envelope.h_object_new != h_new {
            self.failed = true;
            return Err(RmError::Identity("RM alloc reply returned another handle"));
        }
        Ok(envelope)
    }
}

fn check_span(base: u64, length: u64) -> RmResult<()> {
    if base == 0
        || length == 0
        || base % PAGE != 0
        || length % PAGE != 0
        || base.checked_add(length).is_none_or(|end| end > (1 << 47))
    {
        return Err(RmError::Invalid("mapping span must be page aligned below 2^47"));
    }
    Ok(())
}

fn memory_params(
    h_client: u32,
    size: u64,
    vidmem_hints: bool,
) -> RmResult<NvMemoryAllocationParams> {
    let mut flags = NVOS32_ALLOC_FLAGS_MAP_NOT_REQUIRED | NVOS32_ALLOC_FLAGS_ALIGNMENT_FORCE;
    if vidmem_hints {
        flags |= NVOS32_ALLOC_FLAGS_IGNORE_BANK_PLACEMENT | NVOS32_ALLOC_FLAGS_PERSISTENT_VIDMEM;
    }
    let attr = field_set(
        NVOS32_ATTR_LOCATION_PCI,
        NVOS32_ATTR_LOCATION_SHIFT,
        NVOS32_ATTR_LOCATION_MASK,
    )? | field_set(
        NVOS32_ATTR_PHYSICALITY_DEFAULT,
        NVOS32_ATTR_PHYSICALITY_SHIFT,
        NVOS32_ATTR_PHYSICALITY_MASK,
    )?;
    let attr2 = field_set(
        NVOS32_ATTR2_GPU_CACHEABLE_DEFAULT,
        NVOS32_ATTR2_GPU_CACHEABLE_SHIFT,
        NVOS32_ATTR2_GPU_CACHEABLE_MASK,
    )? | field_set(
        NVOS32_ATTR2_ZBC_DEFAULT,
        NVOS32_ATTR2_ZBC_SHIFT,
        NVOS32_ATTR2_ZBC_MASK,
    )?;
    Ok(NvMemoryAllocationParams {
        owner: h_client,
        r#type: NVOS32_TYPE_IMAGE,
        flags,
        attr,
        attr2,
        size,
        alignment: PAGE,
        ..NvMemoryAllocationParams::default()
    })
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn wire_layouts_match_driver_probe() {
        assert_eq!(size_of::<PciInfo>(), 12);
        assert_eq!(offset_of!(PciInfo, vendor_id), 8);
        assert_eq!(offset_of!(PciInfo, device_id), 10);

        assert_eq!(size_of::<CardInfo>(), 72);
        assert_eq!(offset_of!(CardInfo, pci_info), 4);
        assert_eq!(offset_of!(CardInfo, gpu_id), 16);
        assert_eq!(offset_of!(CardInfo, reg_address), 24);
        assert_eq!(offset_of!(CardInfo, minor_number), 56);
        assert_eq!(offset_of!(CardInfo, dev_name), 60);

        assert_eq!(size_of::<RegisterFd>(), 4);
        assert_eq!(size_of::<Nvos00>(), 16);
        assert_eq!(size_of::<Nvos21>(), 32);
        assert_eq!(offset_of!(Nvos21, p_alloc_parms), 16);
        assert_eq!(offset_of!(Nvos21, params_size), 24);
        assert_eq!(offset_of!(Nvos21, status), 28);

        assert_eq!(size_of::<Nvos33>(), 48);
        assert_eq!(offset_of!(Nvos33, offset), 16);
        assert_eq!(offset_of!(Nvos33, length), 24);
        assert_eq!(offset_of!(Nvos33, p_linear_address), 32);
        assert_eq!(offset_of!(Nvos33, status), 40);
        assert_eq!(offset_of!(Nvos33, flags), 44);
        assert_eq!(size_of::<Nvos33WithFd>(), 56);
        assert_eq!(offset_of!(Nvos33WithFd, fd), 48);

        assert_eq!(size_of::<Nvos34>(), 32);
        assert_eq!(offset_of!(Nvos34, p_linear_address), 16);
        assert_eq!(offset_of!(Nvos34, status), 24);

        assert_eq!(size_of::<Nv0000AllocParams>(), 120);
        assert_eq!(offset_of!(Nv0000AllocParams, process_name), 8);
        assert_eq!(offset_of!(Nv0000AllocParams, p_os_pid_info), 112);

        assert_eq!(size_of::<Nv0080AllocParams>(), 56);
        assert_eq!(offset_of!(Nv0080AllocParams, va_space_size), 24);
        assert_eq!(offset_of!(Nv0080AllocParams, va_mode), 48);
        assert_eq!(size_of::<Nv2080AllocParams>(), 4);

        assert_eq!(size_of::<NvMemoryAllocationParams>(), 128);
        assert_eq!(offset_of!(NvMemoryAllocationParams, attr), 24);
        assert_eq!(offset_of!(NvMemoryAllocationParams, format), 32);
        assert_eq!(offset_of!(NvMemoryAllocationParams, range_lo), 48);
        assert_eq!(offset_of!(NvMemoryAllocationParams, size), 64);
        assert_eq!(offset_of!(NvMemoryAllocationParams, offset), 80);
        assert_eq!(offset_of!(NvMemoryAllocationParams, address), 96);
        assert_eq!(offset_of!(NvMemoryAllocationParams, numa_node), 120);
    }

    #[test]
    fn memory_params_match_reference_request() {
        let params = memory_params(0x11, 4096, false).unwrap();
        assert_eq!(params.owner, 0x11);
        assert_eq!(params.r#type, 0);
        assert_eq!(params.flags, 0x8100);
        assert_eq!(params.attr, 1 << 25);
        assert_eq!(params.attr2, 0);
        assert_eq!(params.format, 0);
        assert_eq!(params.alignment, 4096);

        let vidmem = memory_params(0x11, 8192, true).unwrap();
        assert_eq!(vidmem.flags, 0x8160);
    }
}
