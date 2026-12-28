//! NVIDIA vendor module.
//!
//! The native path speaks the open kernel modules' RM ioctl ABI directly
//! through [`rm::RmSession`]: open `/dev/nvidiactl` + `/dev/nvidiaN`,
//! verify the card identity, allocate the client/device/subdevice handle
//! chain, allocate system memory and map it for CPU access. Execution
//! (UVM GPU virtual addresses, channels, QMD submission) is the next
//! increment; the constants and protocol facts proven by the M1L work are
//! recorded in [`m1l`].

pub mod m1l;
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
}

impl Drop for NvidiaM1l {
    fn drop(&mut self) {
        // Release in reverse acquisition order; best effort because a
        // poisoned session refuses further ioctls and the kernel drops
        // the remaining objects when the descriptors close.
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
