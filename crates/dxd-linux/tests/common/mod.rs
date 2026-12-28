//! Shared offline mock for the NVIDIA RM session tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use dxd_linux::nvidia::rm::{
    self, IOCTL_CARD_INFO, IOCTL_REGISTER_FD, IOCTL_RM_ALLOC_NVOS21, IOCTL_RM_FREE,
    IOCTL_RM_MAP_MEMORY_FD, IOCTL_RM_UNMAP_MEMORY, NV01_DEVICE_0, NV01_MEMORY_SYSTEM, NV_OK,
    RmOps, RmSession,
};

pub const CTL_FD: i32 = 10;
pub const DEV_FD: i32 = 11;
pub const CLIENT_HANDLE: u32 = 0x77;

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
}

impl MockState {
    pub fn new() -> Self {
        Self {
            card_vendor: 0x10de,
            card_device: 0x2d05,
            card_minor: 0,
            card_valid: 1,
            rdev_minor: 0,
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
        let fd = match path {
            "/dev/nvidiactl" if first => CTL_FD,
            "/dev/nvidia0" if first => DEV_FD,
            "/dev/nvidiactl" | "/dev/nvidia0" => {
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
        assert_eq!(indirect.as_ref().map(|(offset, _)| *offset), match request {
            IOCTL_RM_ALLOC_NVOS21 => Some(16),
            _ => None,
        });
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
                    other => panic!("unexpected class {other:#x}"),
                }
                put_u32(data, 28, NV_OK);
            }
            IOCTL_RM_FREE => {
                assert_eq!(fd, CTL_FD);
                assert_eq!(data.len(), 16);
                let entry = (u32_at(data, 0), u32_at(data, 4), u32_at(data, 8));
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
                state
                    .maps
                    .push((h_client, h_device, h_memory, map_fd as u32, offset, length, flags));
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
        let result = unsafe {
            libc::mmap(addr as *mut libc::c_void, len, prot, real_flags, -1, 0)
        };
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
