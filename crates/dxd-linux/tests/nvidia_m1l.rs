//! Offline tests for the native NVIDIA `VendorDevice` over the scripted RM
//! session from `common`: allocation, CPU mapping, upload/download and
//! teardown handle flows.

mod common;

use common::*;
use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::vendor::{VendorDevice, VendorError};
use std::sync::{Arc, Mutex};

const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;

fn ready_device() -> (NvidiaM1l, Arc<Mutex<MockState>>) {
    let (mut session, state) = open_session();
    session.alloc_device(H_DEVICE, 0, false).unwrap();
    session.alloc_subdevice(H_SUBDEVICE, 0).unwrap();
    (NvidiaM1l::from_session(session), state)
}

fn open_calls_at(state: &Mutex<MockState>) -> usize {
    state.lock().unwrap().allocs.len()
}

#[test]
fn alloc_gpu_issues_rm_system_memory_with_page_rounded_size() {
    let (mut dev, state) = ready_device();
    assert_eq!(dev.device_name(), "NVIDIA 10de:2d05 at 0000:01:00.0");

    let a = dev.alloc_gpu(4096).unwrap();
    assert_eq!(a.handle, 0x13);
    assert_eq!(a.size, 4096);
    assert_eq!(a.gpu_va, 0);
    assert!(a.cpu_ptr.is_none());

    let b = dev.alloc_gpu(5000).unwrap();
    assert_eq!(b.handle, 0x14);
    assert_eq!(b.size, 8192);
    assert!(b.cpu_ptr.is_none());

    {
        let state = state.lock().unwrap();
        assert_eq!(state.allocs.len(), 5, "client, device, subdevice, two memories");
        let (root, parent, handle, aux) = state.last_alloc();
        assert_eq!((*root, *parent, *handle), (CLIENT_HANDLE, H_DEVICE, 0x14));
        assert_eq!(u64_at(aux, 64), 8192, "page-rounded request size");
        assert_eq!(u64_at(aux, 72), 4096, "alignment");
        assert_eq!(u32_at(aux, 0), CLIENT_HANDLE, "owner");
    }

    // Invalid sizes never reach RM.
    let before = open_calls_at(&state);
    assert!(matches!(dev.alloc_gpu(0), Err(VendorError::InvalidArgument(_))));
    assert!(matches!(
        dev.alloc_gpu(1 << 41),
        Err(VendorError::InvalidArgument(_))
    ));
    assert_eq!(open_calls_at(&state), before);
}

#[test]
fn map_and_unmap_pair_reserves_fixed_span_and_round_trips_bytes() {
    let (mut dev, state) = ready_device();
    let mut mem = dev.alloc_gpu(8192).unwrap();
    assert!(mem.cpu_ptr.is_none());

    dev.map_cpu(&mut mem).unwrap();
    let base = mem.cpu_ptr.unwrap() as u64;
    assert!(base >= 0x400_0000_0000, "mapping comes from the process VA region");
    assert_eq!(base % 4096, 0);
    assert_eq!(mem.size, 8192);

    // The mapping is real memory owned by the test process.
    unsafe {
        let view = std::slice::from_raw_parts_mut(mem.cpu_ptr.unwrap(), 8);
        view.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    // Mapping again is idempotent.
    let mmaps_before = state.lock().unwrap().mmaps.len();
    dev.map_cpu(&mut mem).unwrap();
    assert_eq!(state.lock().unwrap().mmaps.len(), mmaps_before);

    {
        let state = state.lock().unwrap();
        assert_eq!(state.mmaps.len(), 2);
        assert_eq!(state.mmaps[0].0, base);
        assert_eq!(state.mmaps[0].2, 0, "PROT_NONE reservation");
        assert_eq!(state.mmaps[0].4, -1);
        assert_eq!(state.mmaps[1].0, base);
        assert_eq!(state.mmaps[1].2, 3, "read-write materialize");
        assert_eq!(state.mmaps[1].4, state.maps[0].3 as i32, "fresh per-mapping fd");
        assert_eq!(state.maps.len(), 1);
        assert_eq!(
            (state.maps[0].0, state.maps[0].1, state.maps[0].2),
            (CLIENT_HANDLE, H_DEVICE, 0x13)
        );
        assert!(state.maps[0].3 >= 12, "fresh per-mapping fd");
        assert_eq!(state.maps[0].5, 8192);
    }

    dev.unmap_cpu(&mut mem).unwrap();
    assert!(mem.cpu_ptr.is_none());
    {
        let state = state.lock().unwrap();
        assert_eq!(state.unmaps, vec![(CLIENT_HANDLE, H_DEVICE, 0x13, base, 0)]);
        assert_eq!(state.munmaps, vec![(base, 8192)]);
    }

    // Unmapping twice is a no-op, the allocation stays usable.
    dev.unmap_cpu(&mut mem).unwrap();
    assert_eq!(state.lock().unwrap().unmaps.len(), 1);

    // A second allocation lands in the next 2 MiB slot.
    let mut other = dev.alloc_gpu(4096).unwrap();
    dev.map_cpu(&mut other).unwrap();
    assert_eq!(other.cpu_ptr.unwrap() as u64, base + 0x20_0000, "next 2 MiB slot");
    dev.unmap_cpu(&mut other).unwrap();
}

#[test]
fn upload_and_download_use_existing_mapping_or_map_temporarily() {
    let (mut dev, state) = ready_device();
    let mut mem = dev.alloc_gpu(8192).unwrap();
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();

    // Unmapped upload: temp map, copy, temp unmap.
    dev.upload(&mut mem, &payload).unwrap();
    assert!(mem.cpu_ptr.is_none());
    {
        let state = state.lock().unwrap();
        assert_eq!(state.mmaps.len(), 2);
        assert_eq!(state.munmaps.len(), 1);
        assert_eq!(state.munmaps[0].1, 8192);
    }

    // Download through an explicit mapping reads the same bytes.
    dev.map_cpu(&mut mem).unwrap();
    let mut back = vec![0u8; payload.len()];
    dev.download(&mem, &mut back).unwrap();
    assert_eq!(back, payload);
    assert_eq!(mem.cpu_ptr.is_some(), true, "download kept the mapping");
    dev.unmap_cpu(&mut mem).unwrap();

    // Download on an unmapped allocation maps temporarily.
    let mut tail = vec![0xAAu8; 5000];
    dev.download(&mem, &mut tail).unwrap();
    assert_eq!(tail, payload);
    assert_eq!(state.lock().unwrap().munmaps.len(), 3);

    // Bounds are checked before any mapping.
    let mmaps = state.lock().unwrap().mmaps.len();
    let mut big = vec![0u8; 8193];
    assert!(matches!(
        dev.upload(&mut mem, &big),
        Err(VendorError::InvalidArgument(_))
    ));
    assert!(matches!(
        dev.download(&mem, &mut big),
        Err(VendorError::InvalidArgument(_))
    ));
    assert_eq!(state.lock().unwrap().mmaps.len(), mmaps);
    let _ = &mut tail;
}

#[test]
fn free_gpu_unmaps_and_frees_through_rm_and_drop_drains_objects() {
    let (mut dev, state) = ready_device();
    let mut mem = dev.alloc_gpu(8192).unwrap();
    dev.map_cpu(&mut mem).unwrap();
    dev.free_gpu(&mem).unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(state.unmaps.len(), 1, "free unmapped the CPU view");
        assert_eq!(state.freed.last(), Some(&(CLIENT_HANDLE, H_DEVICE, 0x13)));
    }

    let free_before = state.lock().unwrap().freed.len();
    drop(dev);
    {
        let state = state.lock().unwrap();
        let drained = &state.freed[free_before..];
        assert_eq!(
            drained,
            &[
                (CLIENT_HANDLE, H_DEVICE, H_SUBDEVICE),
                (CLIENT_HANDLE, CLIENT_HANDLE, H_DEVICE),
                (CLIENT_HANDLE, 0, CLIENT_HANDLE),
            ]
        );
        assert_eq!(
            state.closed,
            vec![12, DEV_FD, CTL_FD],
            "mapping fd, then dev and ctl descriptors close once"
        );
    }
}

#[test]
fn failed_allocation_poisons_the_session_for_later_calls() {
    let (mut dev, state) = ready_device();
    state.lock().unwrap().fail_alloc_status = Some(0x1f);
    let error = dev.alloc_gpu(4096).err().unwrap();
    assert!(matches!(error, VendorError::Hardware("alloc memory", 0x1f)));
    let calls = state.lock().unwrap().calls.len();
    let error = dev.alloc_gpu(4096).err().unwrap();
    assert!(matches!(error, VendorError::Internal(_)));
    assert_eq!(state.lock().unwrap().calls.len(), calls, "poisoned session is inert");
}

#[test]
fn unmap_acknowledges_the_rm_reported_linear_address() {
    let (mut dev, state) = ready_device();
    // Driver 620 may report its own pLinearAddress in the NVOS33 reply;
    // NVOS34 must carry that address, not the requested base.
    state.lock().unwrap().map_reply_address_delta = 0x2000_0000;
    let mut mem = dev.alloc_gpu(4096).unwrap();
    dev.map_cpu(&mut mem).unwrap();
    let base = mem.cpu_ptr.unwrap() as u64;
    dev.unmap_cpu(&mut mem).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.unmaps.len(), 1);
    assert_eq!(state.unmaps[0].3, base + 0x2000_0000);
}
