//! Shared offline mock for the NVIDIA RM session tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use dxd_linux::nvidia::rm::{
    self, IOCTL_CARD_INFO, IOCTL_REGISTER_FD, IOCTL_RM_ALLOC_NVOS21, IOCTL_RM_CONTROL,
    IOCTL_RM_FREE, IOCTL_RM_MAP_MEMORY_FD, IOCTL_RM_UNMAP_MEMORY, NV_OK, NV01_DEVICE_0,
    NV01_MEMORY_SYSTEM, RmOps, RmSession,
};
use dxd_linux::nvidia::uvm;

pub const CTL_FD: i32 = 10;
pub const DEV_FD: i32 = 11;
pub const CLIENT_HANDLE: u32 = 0x77;
pub const UVM_FD: i32 = 20;
pub const UVM_MM_FD: i32 = 21;
pub const GPU_UUID: [u8; 16] = [
    0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0, 0xf0, 0x01,
];
pub const MOCK_VA_BASE: u64 = 0x4000_0000;
pub const MOCK_VA_LIMIT: u64 = 0x10_0000_0000;
pub const VAS_HANDLE: u32 = 0x12;

#[derive(Default)]
pub struct MockState {
    pub calls: Vec<String>,
    pub opens: Vec<(String, i32)>,
    pub allocs: Vec<(u32, u32, u32, Vec<u8>)>,
    pub freed: Vec<(u32, u32, u32)>,
    pub maps: Vec<(u32, u32, u32, u32, u64, u64, u32)>,
    pub unmaps: Vec<(u32, u32, u32, u64, u32)>,
    pub mmaps: Vec<(u64, usize, i32, i32, i32, i64)>,
    pub munmaps: Vec<(u64, usize)>,
    pub closed: Vec<i32>,
    pub card_vendor: u16,
    pub card_device: u16,
    pub card_minor: u32,
    pub card_valid: u8,
    pub rdev_minor: u32,
    pub fail_alloc_status: Option<u32>,
    pub map_reply_length_delta: i64,
    pub memory_extra_pages: u64,
    /// Persistent per-memory backing storage (memory handle -> bytes),
    /// so content survives unmap/remap like real device memory.
    pub mem_backing: HashMap<u32, Vec<u8>>,
    /// NVOS33 base -> memory handle awaiting materialization.
    pub pending_maps: HashMap<u64, u32>,
    /// Live materialized mappings: base -> (memory handle, length).
    pub live_maps: HashMap<u64, (u32, usize)>,
    /// Next fresh descriptor number handed out by `open`.
    pub fresh_fd: i32,
    /// Offset RM adds to the requested base in the NVOS33 reply address
    /// (driver 620 may report its own pLinearAddress).
    pub map_reply_address_delta: i64,
    /// Last linear address RM reported in an NVOS33 reply.
    pub last_rm_address: u64,
    /// Semantic event trace (alloc/free/UVM call order).
    pub events: Vec<String>,
    /// RM control calls: (h_object, cmd, parameter block).
    pub controls: Vec<(u32, u32, Vec<u8>)>,
    /// GPU UUID reported by the GID control call.
    pub gpu_uuid: [u8; 16],
    /// VASpace allocation reply window [va_base, va_limit).
    pub va_base: u64,
    pub va_limit: u64,
    /// VASpace object handle observed in the RM alloc request.
    pub vas_handle: u32,
    pub uvm_inited: bool,
    pub uvm_mm_inited: bool,
    /// Live UVM external ranges (base, length).
    pub external_ranges: Vec<(u64, u64)>,
    /// UVM mapped external allocations:
    /// (base, length, offset, h_memory, gpu_mapping_type).
    pub gpu_maps: Vec<(u64, u64, u64, u32, u32)>,
    /// When set, UVM_CREATE_EXTERNAL_RANGE fails with this rmStatus.
    pub fail_external_range_status: Option<u32>,
    /// When set, UVM_MAP_EXTERNAL_ALLOCATION fails with this rmStatus.
    pub fail_map_external_status: Option<u32>,
}

impl MockState {
    pub fn new() -> Self {
        Self {
            card_vendor: 0x10de,
            card_device: 0x2d05,
            card_minor: 0,
            card_valid: 1,
            rdev_minor: 0,
            gpu_uuid: GPU_UUID,
            va_base: MOCK_VA_BASE,
            va_limit: MOCK_VA_LIMIT,
            ..Self::default()
        }
    }

    pub fn last_alloc(&self) -> &(u32, u32, u32, Vec<u8>) {
        self.allocs.last().unwrap()
    }
}

pub struct MockOps {
    pub state: Arc<Mutex<MockState>>,
}

pub fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

pub fn u64_at(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(data[offset..offset + 8].try_into().unwrap())
}

pub fn put_u32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

impl RmOps for MockOps {
    fn open(&mut self, path: &str, flags: i32) -> io::Result<i32> {
        let mut state = self.state.lock().unwrap();
        let first = !state.opens.iter().any(|(p, _)| p == path);
        state.opens.push((path.to_string(), flags));
        let uvm_opens = state
            .opens
            .iter()
            .filter(|(p, _)| p == "/dev/nvidia-uvm")
            .count();
        let fd = match path {
            "/dev/nvidiactl" if first => CTL_FD,
            "/dev/nvidia0" if first => DEV_FD,
            "/dev/nvidia-uvm" if uvm_opens == 1 => UVM_FD,
            "/dev/nvidia-uvm" if uvm_opens == 2 => UVM_MM_FD,
            "/dev/nvidiactl" | "/dev/nvidia0" | "/dev/nvidia-uvm" => {
                let fd = state.fresh_fd.max(12);
                state.fresh_fd = fd + 1;
                fd
            }
            other => return Err(io::Error::new(io::ErrorKind::NotFound, other.to_string())),
        };
        Ok(fd)
    }

    fn close(&mut self, fd: i32) -> io::Result<()> {
        self.state.lock().unwrap().closed.push(fd);
        Ok(())
    }

    fn ioctl(
        &mut self,
        fd: i32,
        request: u64,
        data: &mut [u8],
        indirect: Option<(usize, &mut [u8])>,
    ) -> io::Result<i32> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("ioctl:{request:#x}"));
        assert_eq!(
            indirect.as_ref().map(|(offset, _)| *offset),
            match request {
                IOCTL_RM_ALLOC_NVOS21 | IOCTL_RM_CONTROL => Some(16),
                _ => None,
            }
        );
        match request {
            IOCTL_CARD_INFO => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 72);
                assert_eq!(u64_at(data, 16), 0, "valid + padding start zeroed");
                data[0] = state.card_valid;
                // pci_info at offset 4: domain u32, bus/slot/function, pad, vendor u16, device u16.
                put_u32(data, 4, 0);
                data[8] = 1; // bus
                data[9] = 0; // slot
                data[10] = 0; // function
                data[12..14].copy_from_slice(&state.card_vendor.to_le_bytes());
                data[14..16].copy_from_slice(&state.card_device.to_le_bytes());
                put_u32(data, 16, 0xbeef); // gpu_id
                data[56..60].copy_from_slice(&state.card_minor.to_le_bytes());
                data[40..48].copy_from_slice(&0x10_0000u64.to_le_bytes()); // fb_address
                data[48..56].copy_from_slice(&0x8000_0000u64.to_le_bytes()); // fb_size
                data[60..67].copy_from_slice(b"nvidia0");
            }
            IOCTL_REGISTER_FD => {
                assert_eq!(fd, DEV_FD);
                assert_eq!(data.len(), 4);
                assert_eq!(u32_at(data, 0), CTL_FD as u32);
            }
            IOCTL_RM_ALLOC_NVOS21 => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 32);
                let h_root = u32_at(data, 0);
                let h_parent = u32_at(data, 4);
                let h_new = u32_at(data, 8);
                let h_class = u32_at(data, 12);
                let params_size = u32_at(data, 24);
                let (_, aux) = indirect.expect("alloc carries parameter block");
                assert_eq!(aux.len() as u32, params_size);
                state.allocs.push((h_root, h_parent, h_new, aux.to_vec()));
                if let Some(status) = state.fail_alloc_status.take() {
                    put_u32(data, 28, status);
                    return Ok(0);
                }
                state.events.push(format!("alloc:{h_class:#x}:{h_new:#x}"));
                match h_class {
                    rm::NV01_ROOT_CLIENT => {
                        assert_eq!(h_root, 0);
                        assert_eq!(h_parent, 0);
                        assert_eq!(h_new, 0);
                        assert_eq!(aux.len(), 120);
                        put_u32(data, 8, CLIENT_HANDLE);
                    }
                    NV01_DEVICE_0 => {
                        assert_eq!(h_root, CLIENT_HANDLE);
                        assert_eq!(h_parent, CLIENT_HANDLE);
                        assert_eq!(aux.len(), 56);
                        assert_eq!(u32_at(aux, 0), 0, "device id");
                        assert_eq!(u32_at(aux, 48), 0, "optional multiple vaspaces");
                    }
                    rm::NV20_SUBDEVICE_0 => {
                        assert_eq!(h_root, CLIENT_HANDLE);
                        assert_eq!(aux.len(), 4);
                    }
                    NV01_MEMORY_SYSTEM => {
                        assert_eq!(h_root, CLIENT_HANDLE);
                        assert_eq!(aux.len(), 128);
                        let requested = u64_at(aux, 64);
                        let returned = requested + state.memory_extra_pages * rm::PAGE;
                        aux[64..72].copy_from_slice(&returned.to_le_bytes());
                        put_u32(aux, 24, 1 << 25); // attr: location PCI
                        put_u32(aux, 32, 6); // format: generic memory
                    }
                    uvm::FERMI_VASPACE_A => {
                        assert_eq!(h_root, CLIENT_HANDLE);
                        assert_eq!(h_parent, 0x10, "vaspace is allocated under the device");
                        assert_eq!(aux.len(), 56);
                        assert_eq!(u32_at(aux, 0), 0, "GPU_NEW index");
                        assert_eq!(u32_at(aux, 4), 8, "externally owned flag");
                        state.vas_handle = h_new;
                        aux[8..16].copy_from_slice(&state.va_limit.to_le_bytes());
                        aux[40..48].copy_from_slice(&state.va_base.to_le_bytes());
                    }
                    other => panic!("unexpected class {other:#x}"),
                }
                put_u32(data, 28, NV_OK);
            }
            IOCTL_RM_FREE => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 16);
                let entry = (u32_at(data, 0), u32_at(data, 4), u32_at(data, 8));
                state.events.push(format!("free:{:#x}", entry.2));
                state.freed.push(entry);
                put_u32(data, 12, NV_OK);
            }
            IOCTL_RM_MAP_MEMORY_FD => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 56);
                let h_client = u32_at(data, 0);
                let h_device = u32_at(data, 4);
                let h_memory = u32_at(data, 8);
                let offset = u64_at(data, 16);
                let length = u64_at(data, 24);
                let base = u64_at(data, 32);
                let flags = u32_at(data, 44);
                let map_fd = u32_at(data, 48) as i32;
                assert!(
                    map_fd >= 12,
                    "NVOS33 must carry a fresh per-mapping descriptor, got {map_fd}"
                );
                state.maps.push((
                    h_client,
                    h_device,
                    h_memory,
                    map_fd as u32,
                    offset,
                    length,
                    flags,
                ));
                assert_eq!(base % rm::PAGE, 0);
                state.pending_maps.insert(base, h_memory);
                let echo = (length as i64 + state.map_reply_length_delta) as u64;
                data[24..32].copy_from_slice(&echo.to_le_bytes());
                let rm_address = (base as i64 + state.map_reply_address_delta) as u64;
                data[32..40].copy_from_slice(&rm_address.to_le_bytes());
                state.last_rm_address = rm_address;
                put_u32(data, 40, NV_OK);
            }
            IOCTL_RM_UNMAP_MEMORY => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 32);
                let address = u64_at(data, 16);
                state.unmaps.push((
                    u32_at(data, 0),
                    u32_at(data, 4),
                    u32_at(data, 8),
                    address,
                    u32_at(data, 28),
                ));
                if address == state.last_rm_address {
                    put_u32(data, 24, NV_OK);
                } else {
                    // Emulate RM rejecting an unacknowledged linear address.
                    put_u32(data, 24, 0x57);
                }
            }
            IOCTL_RM_CONTROL => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 32);
                let h_client = u32_at(data, 0);
                let h_object = u32_at(data, 4);
                let cmd = u32_at(data, 8);
                let flags = u32_at(data, 12);
                let params_size = u32_at(data, 24);
                let (_, aux) = indirect.expect("control call carries parameter block");
                assert_eq!(aux.len() as u32, params_size);
                assert_eq!(h_client, CLIENT_HANDLE);
                assert_eq!(flags, 0);
                state.controls.push((h_object, cmd, aux.to_vec()));
                match cmd {
                    uvm::NV2080_CTRL_CMD_GPU_GET_GID_INFO => {
                        assert_eq!(h_object, 0x11, "GID query goes to the subdevice");
                        assert_eq!(aux.len(), 268);
                        assert_eq!(u32_at(aux, 0), 0, "index");
                        assert_eq!(u32_at(aux, 4), 2, "GPU/SHA1/binary GID flags");
                        assert_eq!(u32_at(aux, 8), 16, "GID length");
                        aux[12..28].copy_from_slice(&state.gpu_uuid);
                        state.events.push("control:gid_info".to_string());
                    }
                    other => panic!("unexpected control command {other:#x}"),
                }
                put_u32(data, 28, NV_OK);
            }
            uvm::UVM_INITIALIZE => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 16);
                assert_eq!(u64_at(data, 0), 0, "initialize flags");
                assert!(!state.uvm_inited, "UVM initialized twice");
                state.uvm_inited = true;
                state.events.push("uvm:initialize".to_string());
                put_u32(data, 8, NV_OK);
            }
            uvm::UVM_MM_INITIALIZE => {
                assert_eq!(fd, UVM_MM_FD);
                assert_eq!(data.len(), 8);
                assert_eq!(
                    u32_at(data, 0) as i32,
                    UVM_FD,
                    "uvmFd is the first uvm descriptor"
                );
                assert!(state.uvm_inited && !state.uvm_mm_inited);
                state.uvm_mm_inited = true;
                state.events.push("uvm:mm_initialize".to_string());
                put_u32(data, 4, NV_OK);
            }
            uvm::UVM_REGISTER_GPU => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 40);
                assert_eq!(&data[0..16], &state.gpu_uuid);
                assert_eq!(data[16], 0, "numaEnabled");
                assert_eq!(u32_at(data, 20), 0, "numaNodeId");
                assert_eq!(u32_at(data, 24) as i32, CTL_FD, "rmCtrlFd");
                assert_eq!(u32_at(data, 28), CLIENT_HANDLE, "hClient");
                assert_eq!(u32_at(data, 32), 0, "hSmcPartRef");
                state.events.push("uvm:register_gpu".to_string());
                put_u32(data, 36, NV_OK);
            }
            uvm::UVM_REGISTER_GPU_VASPACE => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 32);
                assert_eq!(&data[0..16], &state.gpu_uuid);
                assert_eq!(u32_at(data, 16) as i32, CTL_FD, "rmCtrlFd");
                assert_eq!(u32_at(data, 20), CLIENT_HANDLE, "hClient");
                assert_eq!(u32_at(data, 24), state.vas_handle, "hVaSpace");
                assert_ne!(state.vas_handle, 0);
                state.events.push("uvm:register_vaspace".to_string());
                put_u32(data, 28, NV_OK);
            }
            uvm::UVM_CREATE_EXTERNAL_RANGE => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 24);
                let base = u64_at(data, 0);
                let length = u64_at(data, 8);
                assert_eq!(base % rm::PAGE, 0);
                assert_eq!(length % rm::PAGE, 0);
                assert!(base >= state.va_base && base + length <= state.va_limit);
                state
                    .events
                    .push(format!("uvm:create_external_range:{base:#x}:{length:#x}"));
                if let Some(status) = state.fail_external_range_status.take() {
                    put_u32(data, 16, status);
                    return Ok(0);
                }
                assert!(
                    !state
                        .external_ranges
                        .iter()
                        .any(|&(b, l)| { base < b + l && b < base + length }),
                    "overlapping UVM external range"
                );
                state.external_ranges.push((base, length));
                put_u32(data, 16, NV_OK);
            }
            uvm::UVM_MAP_EXTERNAL_ALLOCATION => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 9264);
                let base = u64_at(data, 0);
                let length = u64_at(data, 8);
                let offset = u64_at(data, 16);
                assert_eq!(offset, 0);
                assert_eq!(
                    &data[24..40],
                    &state.gpu_uuid,
                    "perGpuAttributes[0].gpuUuid"
                );
                let mapping_type = u32_at(data, 40);
                assert!((1..=3).contains(&mapping_type));
                assert_eq!(u32_at(data, 44), 0, "caching default");
                assert_eq!(u32_at(data, 48), 0, "format default");
                assert_eq!(u32_at(data, 52), 0, "element bits default");
                assert_eq!(u32_at(data, 56), 0, "compression default");
                assert_eq!(u64_at(data, 9240), 1, "gpuAttributesCount");
                assert_eq!(u32_at(data, 9248) as i32, CTL_FD);
                assert_eq!(u32_at(data, 9252), CLIENT_HANDLE);
                let h_memory = u32_at(data, 9256);
                assert_eq!(
                    state
                        .external_ranges
                        .iter()
                        .any(|&(b, l)| b == base && l == length),
                    true,
                    "map requires a matching external range"
                );
                state.events.push(format!(
                    "uvm:map_external:{base:#x}:{length:#x}:{h_memory:#x}:{mapping_type}"
                ));
                if let Some(status) = state.fail_map_external_status.take() {
                    put_u32(data, 9260, status);
                    return Ok(0);
                }
                state
                    .gpu_maps
                    .push((base, length, offset, h_memory, mapping_type));
                put_u32(data, 9260, NV_OK);
            }
            uvm::UVM_FREE => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 16);
                let base = u64_at(data, 0);
                let index = state
                    .external_ranges
                    .iter()
                    .position(|&(b, _)| b == base)
                    .expect("free of unknown external range");
                state.external_ranges.remove(index);
                state.gpu_maps.retain(|&(b, _, _, _, _)| b != base);
                state.events.push(format!("uvm:free:{base:#x}"));
                put_u32(data, 8, NV_OK);
            }
            uvm::UVM_UNREGISTER_GPU_VASPACE => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 20);
                assert_eq!(&data[0..16], &state.gpu_uuid);
                assert!(
                    state.external_ranges.is_empty(),
                    "ranges freed before unregister"
                );
                state.events.push("uvm:unregister_vaspace".to_string());
                put_u32(data, 16, NV_OK);
            }
            uvm::UVM_UNREGISTER_GPU => {
                assert_eq!(fd, UVM_FD);
                assert_eq!(data.len(), 20);
                assert_eq!(&data[0..16], &state.gpu_uuid);
                state.events.push("uvm:unregister_gpu".to_string());
                put_u32(data, 16, NV_OK);
            }
            other => panic!("unexpected ioctl request {other:#x}"),
        }
        Ok(0)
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
        let mut state = self.state.lock().unwrap();
        state
            .mmaps
            .push((addr as u64, len, prot, flags, fd, offset));
        let base = addr as u64;
        // A materialized mapping (read-write fixed) is backed by the
        // memory handle recorded in the preceding NVOS33 call. Preserve
        // the old contents before replacing the VMA, then restore the
        // per-memory backing into the new mapping.
        let backing_for = if addr.is_null() {
            None
        } else if let Some(handle) = state.pending_maps.get(&base).copied() {
            if let Some((old_handle, old_len)) = state.live_maps.remove(&base) {
                // SAFETY: the live mapping covers `old_len` bytes.
                let old = unsafe { std::slice::from_raw_parts(addr, old_len) };
                state.mem_backing.insert(old_handle, old.to_vec());
            }
            Some(handle)
        } else {
            None
        };
        // SAFETY: a fixed anonymous mapping replaces any existing mapping
        // at the test-chosen address; the caller owns the returned range.
        let real_flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        let result = unsafe { libc::mmap(addr as *mut libc::c_void, len, prot, real_flags, -1, 0) };
        if result == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        if let Some(handle) = backing_for {
            let backing = state.mem_backing.entry(handle).or_default();
            if backing.len() < len {
                backing.resize(len, 0);
            }
            // SAFETY: `result` points to a fresh mapping of `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(backing.as_ptr(), result as *mut u8, len);
            }
            state.live_maps.insert(base, (handle, len));
        }
        Ok(result as *mut u8)
    }

    fn munmap(&mut self, addr: *mut u8, len: usize) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.munmaps.push((addr as u64, len));
        let base = addr as u64;
        if let Some((handle, mapped_len)) = state.live_maps.remove(&base) {
            let n = mapped_len.min(len);
            // SAFETY: the live mapping covers `mapped_len` bytes.
            let data = unsafe { std::slice::from_raw_parts(addr, n) };
            state.mem_backing.insert(handle, data.to_vec());
        }
        // SAFETY: unmapping a range owned by the mock session.
        if unsafe { libc::munmap(addr as *mut libc::c_void, len) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn device_numbers(&mut self, fd: i32) -> io::Result<(u32, u32)> {
        assert_eq!(fd, DEV_FD);
        Ok((195, self.state.lock().unwrap().rdev_minor))
    }
}

pub fn open_session() -> (RmSession, Arc<Mutex<MockState>>) {
    let state = Arc::new(Mutex::new(MockState::new()));
    let ops = Box::new(MockOps {
        state: state.clone(),
    });
    let session = RmSession::open(ops, "/dev/nvidiactl", "/dev/nvidia0", 0x10de, Some(0x2d05))
        .expect("mock session opens");
    (session, state)
}
