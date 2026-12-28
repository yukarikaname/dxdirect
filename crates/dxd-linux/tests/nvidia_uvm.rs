//! Offline tests for the native NVIDIA device with the UVM GPU VA layer:
//! GPU virtual addresses assigned by `NvidiaM1l`, external range mapping,
//! rollback/poisoning and teardown ordering.

mod common;

use common::*;
use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::vendor::{VendorDevice, VendorError};
use std::sync::{Arc, Mutex};

const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;

fn uvm_device() -> (NvidiaM1l, Arc<Mutex<MockState>>) {
    let (mut session, state) = open_session();
    session.alloc_device(H_DEVICE, 0, false).unwrap();
    session.alloc_subdevice(H_SUBDEVICE, 0).unwrap();
    session.init_uvm().unwrap();
    session.register_gpu().unwrap();
    session.alloc_vaspace(VAS_HANDLE).unwrap();
    session.register_vaspace().unwrap();
    (NvidiaM1l::from_session(session), state)
}

fn events_tail(events: &[String], n: usize) -> Vec<String> {
    events[events.len() - n..].to_vec()
}

#[test]
fn alloc_gpu_maps_uvm_external_ranges_and_returns_gpu_vas() {
    let (mut dev, state) = uvm_device();

    let mut a = dev.alloc_gpu(4096).unwrap();
    assert_eq!((a.handle, a.size, a.gpu_va), (0x13, 4096, 0x4000_0000));
    let b = dev.alloc_gpu(5000).unwrap();
    assert_eq!((b.handle, b.size, b.gpu_va), (0x14, 8192, 0x4000_1000));
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.gpu_maps,
            vec![
                (0x4000_0000, 4096, 0, 0x13, 1),
                (0x4000_1000, 8192, 0, 0x14, 1),
            ],
            "each allocation creates and maps an external range in its VA slot"
        );
        assert_eq!(
            events_tail(&state.events, 3),
            vec![
                format!("alloc:{:#x}:0x14", 0x3eu32),
                "uvm:create_external_range:0x40001000:0x2000".to_string(),
                "uvm:map_external:0x40001000:0x2000:0x14:1".to_string(),
            ]
        );
    }

    // CPU upload/download still works on top of the UVM-mapped memory.
    let payload: Vec<u8> = (0..4096u32).map(|i| (i % 253) as u8).collect();
    dev.upload(&mut a, &payload).unwrap();
    let mut back = vec![0u8; 4096];
    dev.download(&a, &mut back).unwrap();
    assert_eq!(back, payload);

    // Freeing b drops the UVM mapping before the RM object.
    dev.free_gpu(&b).unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(
            events_tail(&state.events, 2),
            vec!["uvm:free:0x40001000".to_string(), "free:0x14".to_string()]
        );
        assert_eq!(state.external_ranges, vec![(0x4000_0000, 4096)]);
    }

    // Mapping a for CPU and freeing it: UVM free first, then NVOS34, then
    // RM free.
    dev.map_cpu(&mut a).unwrap();
    dev.free_gpu(&a).unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(
            events_tail(&state.events, 2),
            vec!["uvm:free:0x40000000".to_string(), "free:0x13".to_string()]
        );
        assert!(state.external_ranges.is_empty());
        assert_eq!(state.unmaps.len(), 3, "two temp maps + explicit map");
    }

    drop(dev);
    let state = state.lock().unwrap();
    assert_eq!(
        events_tail(&state.events, 6),
        vec![
            "uvm:unregister_vaspace".to_string(),
            format!("free:{VAS_HANDLE:#x}"),
            "uvm:unregister_gpu".to_string(),
            format!("free:{H_SUBDEVICE:#x}"),
            format!("free:{H_DEVICE:#x}"),
            format!("free:{CLIENT_HANDLE:#x}"),
        ]
    );
    assert_eq!(
        state.closed,
        vec![12, 13, 14, UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD],
        "per-mapping fds, UVM descriptors, then dev and ctl close once"
    );
}

#[test]
fn uvm_external_range_failure_rolls_back_and_poisons_the_device() {
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().fail_external_range_status = Some(0x57);
    let error = dev.alloc_gpu(4096).unwrap_err();
    assert!(matches!(
        error,
        VendorError::Hardware("uvm create external range", 0x57)
    ));
    {
        let state = state.lock().unwrap();
        assert!(state.external_ranges.is_empty());
        assert!(state.gpu_maps.is_empty());
        assert!(
            state
                .events
                .last()
                .unwrap()
                .starts_with("uvm:create_external_range:")
        );
        assert_eq!(state.freed, vec![], "no cleanup ioctl after the failure");
    }
    let calls_before = state.lock().unwrap().calls.len();
    let freed_before = state.lock().unwrap().freed.len();
    drop(dev);
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.calls.len(),
            calls_before,
            "poisoned: no further ioctl"
        );
        assert_eq!(state.freed.len(), freed_before);
        assert_eq!(state.closed, vec![UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD]);
    }
}

#[test]
fn uvm_map_failure_after_range_creation_poisons_the_device() {
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().fail_map_external_status = Some(0x66);
    let error = dev.alloc_gpu(4096).unwrap_err();
    assert!(matches!(
        error,
        VendorError::Hardware("uvm map external allocation", 0x66)
    ));
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.external_ranges,
            vec![(0x4000_0000, 4096)],
            "range stays until the process/UVm descriptor closes"
        );
        assert!(state.gpu_maps.is_empty());
        assert!(
            state
                .events
                .last()
                .unwrap()
                .starts_with("uvm:map_external:"),
            "no cleanup ioctl after poisoning"
        );
    }
    drop(dev);
}

#[test]
fn alloc_gpu_rejects_gpu_va_window_exhaustion_before_rm_alloc() {
    let (mut session, state) = open_session();
    session.alloc_device(H_DEVICE, 0, false).unwrap();
    session.alloc_subdevice(H_SUBDEVICE, 0).unwrap();
    session.init_uvm().unwrap();
    session.register_gpu().unwrap();
    state.lock().unwrap().va_limit = MOCK_VA_BASE + 4096;
    session.alloc_vaspace(VAS_HANDLE).unwrap();
    session.register_vaspace().unwrap();
    let mut dev = NvidiaM1l::from_session(session);

    let first = dev.alloc_gpu(4096).unwrap();
    assert_eq!(first.gpu_va, MOCK_VA_BASE);
    let allocs_before = state.lock().unwrap().allocs.len();
    let error = dev.alloc_gpu(4096).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));
    assert_eq!(
        state.lock().unwrap().allocs.len(),
        allocs_before,
        "window check happens before the RM allocation"
    );
    dev.free_gpu(&first).unwrap();
}
