//! Offline tests for the native NVIDIA UVM layer (GPU registration,
//! VASpace registration, external ranges and external allocation mappings)
//! over the shared scripted RM/UVM mock in `common`.

mod common;

use common::*;
use dxd_linux::nvidia::rm::{RmError, RmSession};
use dxd_linux::nvidia::uvm;
use std::sync::{Arc, Mutex};

const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;

fn identified_session() -> (RmSession, Arc<Mutex<MockState>>) {
    let (mut session, state) = open_session();
    session.alloc_device(H_DEVICE, 0, false).unwrap();
    session.alloc_subdevice(H_SUBDEVICE, 0).unwrap();
    (session, state)
}

fn uvm_ready_session() -> (RmSession, Arc<Mutex<MockState>>) {
    let (mut session, state) = identified_session();
    session.init_uvm().unwrap();
    session.register_gpu().unwrap();
    assert_eq!(
        session.alloc_vaspace(VAS_HANDLE).unwrap(),
        (MOCK_VA_BASE, MOCK_VA_LIMIT)
    );
    session.register_vaspace().unwrap();
    (session, state)
}

fn event_count(state: &Mutex<MockState>) -> usize {
    state.lock().unwrap().events.len()
}

#[test]
fn uvm_bringup_initializes_registers_gpu_and_vaspace() {
    let (mut session, state) = identified_session();
    session.init_uvm().unwrap();
    {
        let state = state.lock().unwrap();
        assert!(state.uvm_inited && state.uvm_mm_inited);
        assert_eq!(
            state
                .opens
                .iter()
                .filter(|(p, _)| p == "/dev/nvidia-uvm")
                .count(),
            2,
            "uvm and uvm_mm descriptors"
        );
        assert_eq!(
            &state.events[state.events.len() - 2..],
            &[
                "uvm:initialize".to_string(),
                "uvm:mm_initialize".to_string()
            ]
        );
    }
    assert_eq!(session.gpu_uuid(), None);
    assert_eq!(session.va_space(), None);

    session.register_gpu().unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(state.controls.len(), 1);
        assert_eq!(
            (state.controls[0].0, state.controls[0].1),
            (H_SUBDEVICE, uvm::NV2080_CTRL_CMD_GPU_GET_GID_INFO)
        );
        assert_eq!(state.controls[0].2.len(), 268);
        assert_eq!(session.gpu_uuid(), Some(GPU_UUID));
    }

    assert_eq!(
        session.alloc_vaspace(VAS_HANDLE).unwrap(),
        (MOCK_VA_BASE, MOCK_VA_LIMIT)
    );
    assert_eq!(session.va_space(), None, "not visible until registered");
    session.register_vaspace().unwrap();
    assert_eq!(session.va_space(), Some((MOCK_VA_BASE, MOCK_VA_LIMIT)));
    {
        let state = state.lock().unwrap();
        assert_eq!(state.vas_handle, VAS_HANDLE);
        assert_eq!(
            &state.events[state.events.len() - 3..],
            &[
                "uvm:register_gpu".to_string(),
                format!("alloc:{:#x}:{VAS_HANDLE:#x}", uvm::FERMI_VASPACE_A),
                "uvm:register_vaspace".to_string(),
            ]
        );
        let vas_alloc = state
            .allocs
            .iter()
            .find(|(_, _, handle, _)| *handle == VAS_HANDLE)
            .unwrap();
        assert_eq!(
            (vas_alloc.0, vas_alloc.1),
            (CLIENT_HANDLE, H_DEVICE),
            "vaspace root/client and parent/device"
        );
    }
}

#[test]
fn uvm_ordering_and_argument_validation_never_reach_the_driver() {
    let (mut session, state) = identified_session();
    let before = event_count(&state);

    assert!(matches!(session.register_gpu(), Err(RmError::Invalid(_))));
    assert!(matches!(
        session.register_vaspace(),
        Err(RmError::Invalid(_))
    ));
    assert!(matches!(
        session.create_external_range(MOCK_VA_BASE, 4096),
        Err(RmError::Invalid(_))
    ));
    assert!(matches!(
        session.map_external_allocation(MOCK_VA_BASE, 4096, 0, 0x13, 1),
        Err(RmError::Invalid(_))
    ));

    session.init_uvm().unwrap();
    assert!(
        matches!(session.init_uvm(), Err(RmError::Invalid(_))),
        "UVM initializes once per session"
    );
    assert!(matches!(
        session.register_vaspace(),
        Err(RmError::Invalid(_))
    ));
    assert!(matches!(
        session.alloc_vaspace(H_DEVICE),
        Err(RmError::Invalid(_))
    ));
    assert!(matches!(
        session.alloc_vaspace(CLIENT_HANDLE),
        Err(RmError::Invalid(_))
    ));
    session.register_gpu().unwrap();
    session.alloc_vaspace(VAS_HANDLE).unwrap();
    assert!(
        matches!(session.alloc_vaspace(0x30), Err(RmError::Invalid(_))),
        "one VASpace per session"
    );
    session.register_vaspace().unwrap();

    let after_ready = event_count(&state);
    // Rejected spans / mapping arguments stay pre-effect.
    for (base, length) in [
        (0, 4096),
        (MOCK_VA_BASE + 1, 4096),
        (MOCK_VA_BASE, 1000),
        (MOCK_VA_BASE - 4096, 4096),
        (MOCK_VA_LIMIT, 4096),
        (MOCK_VA_LIMIT - 4096, 8192),
        (u64::MAX - 4095, 4096),
    ] {
        assert!(
            matches!(
                session.create_external_range(base, length),
                Err(RmError::Invalid(_))
            ),
            "range {base:#x}+{length:#x} must be rejected"
        );
    }
    assert!(matches!(
        session.map_external_allocation(MOCK_VA_BASE, 4096, 4096, 0x13, 1),
        Err(RmError::Invalid(_))
    ));
    for bad_type in [0, 4, u32::MAX] {
        assert!(matches!(
            session.map_external_allocation(MOCK_VA_BASE, 4096, 0, 0x13, bad_type),
            Err(RmError::Invalid(_))
        ));
    }
    assert!(matches!(
        session.map_external_allocation(MOCK_VA_BASE, 4096, 0, 0, 1),
        Err(RmError::Invalid(_))
    ));
    assert_eq!(event_count(&state), after_ready, "no driver ioctl issued");
    assert_ne!(before, after_ready);
    // The session is still healthy after all pre-effect rejections.
    session.create_external_range(MOCK_VA_BASE, 4096).unwrap();
    session
        .map_external_allocation(MOCK_VA_BASE, 4096, 0, 0x13, 1)
        .unwrap();
}

#[test]
fn uvm_external_range_map_and_free_lifecycle() {
    let (mut session, state) = uvm_ready_session();
    let base = MOCK_VA_BASE;
    session.create_external_range(base, 8192).unwrap();
    session
        .map_external_allocation(base, 8192, 0, 0x13, uvm::UVM_MAPPING_TYPE_READ_WRITE_ATOMIC)
        .unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(state.external_ranges, vec![(base, 8192)]);
        assert_eq!(state.gpu_maps, vec![(base, 8192, 0, 0x13, 1)]);
        assert_eq!(
            &state.events[state.events.len() - 2..],
            &[
                format!("uvm:create_external_range:{base:#x}:0x2000"),
                format!("uvm:map_external:{base:#x}:0x2000:0x13:1"),
            ]
        );
    }
    session.free_external_range(base).unwrap();
    {
        let state = state.lock().unwrap();
        assert!(state.external_ranges.is_empty());
        assert!(state.gpu_maps.is_empty());
        assert!(state.events.last().unwrap().starts_with("uvm:free:"));
    }

    // Read/write and read-only mapping types are accepted as well.
    let rw = base + 0x2000;
    let ro = base + 0x4000;
    session.create_external_range(rw, 4096).unwrap();
    session
        .map_external_allocation(rw, 4096, 0, 0x14, uvm::UVM_MAPPING_TYPE_READ_WRITE)
        .unwrap();
    session.create_external_range(ro, 4096).unwrap();
    session
        .map_external_allocation(ro, 4096, 0, 0x15, uvm::UVM_MAPPING_TYPE_READ_ONLY)
        .unwrap();
    let state = state.lock().unwrap();
    assert_eq!(
        state.gpu_maps,
        vec![(rw, 4096, 0, 0x14, 2), (ro, 4096, 0, 0x15, 3)]
    );
}

#[test]
fn uvm_external_range_failure_poisons_the_session() {
    let (mut session, state) = uvm_ready_session();
    state.lock().unwrap().fail_external_range_status = Some(0x57);
    let error = session
        .create_external_range(MOCK_VA_BASE, 4096)
        .err()
        .unwrap();
    assert!(matches!(error, RmError::Status { status: 0x57, .. }));
    let calls = state.lock().unwrap().calls.len();
    assert!(matches!(
        session.create_external_range(MOCK_VA_BASE, 4096),
        Err(RmError::Device(_))
    ));
    assert!(matches!(
        session.unregister_vaspace(),
        Err(RmError::Device(_))
    ));
    assert_eq!(
        state.lock().unwrap().calls.len(),
        calls,
        "poisoned: no ioctl"
    );

    // Teardown on a poisoned session issues no UVM ioctls and closes both
    // UVM descriptors.
    session.uvm_teardown();
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.calls.len(),
            calls,
            "teardown issues no ioctl when poisoned"
        );
        assert_eq!(state.closed, vec![UVM_MM_FD, UVM_FD]);
    }
}

#[test]
fn uvm_map_failure_after_range_creation_poisons_the_session() {
    let (mut session, state) = uvm_ready_session();
    session.create_external_range(MOCK_VA_BASE, 4096).unwrap();
    state.lock().unwrap().fail_map_external_status = Some(0x66);
    let error = session
        .map_external_allocation(MOCK_VA_BASE, 4096, 0, 0x13, 1)
        .err()
        .unwrap();
    assert!(matches!(error, RmError::Status { status: 0x66, .. }));
    assert!(session.free_external_range(MOCK_VA_BASE).is_err());
    let state = state.lock().unwrap();
    assert_eq!(state.external_ranges, vec![(MOCK_VA_BASE, 4096)]);
    assert!(state.gpu_maps.is_empty());
    assert!(
        state
            .events
            .last()
            .unwrap()
            .starts_with("uvm:map_external:"),
        "no free attempted after the failure"
    );
}

#[test]
fn uvm_teardown_unregisters_and_frees_vaspace_in_reverse_order() {
    let (mut session, state) = uvm_ready_session();
    session.uvm_teardown();
    {
        let state = state.lock().unwrap();
        let tail = &state.events[state.events.len() - 3..];
        assert_eq!(
            tail,
            &[
                "uvm:unregister_vaspace".to_string(),
                format!("free:{VAS_HANDLE:#x}"),
                "uvm:unregister_gpu".to_string(),
            ]
        );
        assert_eq!(
            state.freed.last(),
            Some(&(CLIENT_HANDLE, H_DEVICE, VAS_HANDLE))
        );
        assert_eq!(state.closed, vec![UVM_MM_FD, UVM_FD]);
    }
    // A second teardown is inert; dropping the session closes dev then ctl.
    session.uvm_teardown();
    drop(session);
    let state = state.lock().unwrap();
    assert_eq!(state.calls.iter().filter(|c| *c == "ioctl:0x1a").count(), 1);
    assert_eq!(state.closed, vec![UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD]);
}
