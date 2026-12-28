//! Offline tests for the F1j channel bring-up: the proven object chain
//! (USERMODE / TSG / context share / channel / compute), the RM control
//! calls, the UVM context region registration, rollback and teardown
//! ordering — all against the scripted RM/UVM mock.

mod common;

use common::*;
use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::nvidia::channel;
use dxd_linux::nvidia::rm;
use dxd_linux::vendor::VendorError;
use std::sync::{Arc, Mutex};

const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;

/// The default mock context size (the M1L probe on the RTX 5060) and the
/// 2 MiB-rounded region the proven profile derives from it.
const CTX_TOTAL: u64 = 62_078_976;
const REGION_LENGTH: u64 = 62_914_560; // 30 x 2 MiB
const REGION_BASE: u64 = 0x4020_0000; // arena 0x4000_0000 + 0x1000, aligned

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
fn channel_bringup_follows_the_proven_sequence() {
    let (mut dev, state) = uvm_device();
    let binding = dev.bring_up_channel().expect("channel bring-up");

    assert_eq!(
        (
            binding.h_usermode,
            binding.h_tsg,
            binding.h_context,
            binding.h_channel,
            binding.h_compute
        ),
        (0x15, 0x16, 0x17, 0x18, 0x19)
    );
    assert!(binding.usermode_base != 0 && binding.usermode_base % rm::PAGE == 0);
    assert_eq!(
        binding.doorbell,
        binding.usermode_base + channel::NOTIFY_CHANNEL_PENDING_OFFSET
    );
    assert_eq!(binding.arena_handle, 0x13);
    assert_eq!(binding.arena_gpu_va, MOCK_VA_BASE);
    assert_eq!(binding.ring_gpu_va, MOCK_VA_BASE + 0);
    assert_eq!(binding.region_base, REGION_BASE);
    assert_eq!(binding.region_length, REGION_LENGTH);
    assert_eq!(binding.token, 0x5150);

    // The freshly mapped USERD must read as empty.
    // SAFETY: the usermode mapping covers NV_USERMODE_SIZE bytes.
    let userd = unsafe { &*(binding.usermode_base as *const channel::Nvc56fControl) };
    assert_eq!((userd.gp_get, userd.gp_put), (0, 0));

    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.registered_channels,
            vec![(0x18, REGION_BASE, REGION_LENGTH)]
        );
        assert_eq!(state.gpfifo_schedules, vec![true]);
        assert_eq!(
            events_tail(&state.events, 12),
            vec![
                "alloc:0xc461:0x15".to_string(),
                "alloc:0xa06c:0x16".to_string(),
                "alloc:0x9067:0x17".to_string(),
                "alloc:0x3e:0x13".to_string(),
                format!("uvm:create_external_range:{MOCK_VA_BASE:#x}:0x1000"),
                format!("uvm:map_external:{MOCK_VA_BASE:#x}:0x1000:0x13:1"),
                "alloc:0xc56f:0x18".to_string(),
                "alloc:0xcec0:0x19".to_string(),
                "control:ctx_size".to_string(),
                format!("uvm:register_channel:{REGION_BASE:#x}:{REGION_LENGTH:#x}:0x18"),
                "control:token".to_string(),
                "control:schedule:1".to_string(),
            ],
            "the bring-up must follow the proven allocation + control order"
        );
    }

    // A second bring-up is refused while the channel is live.
    let error = dev.bring_up_channel().unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));
}

#[test]
fn tear_down_channel_releases_in_reverse_order() {
    let (mut dev, state) = uvm_device();
    let binding = dev.bring_up_channel().expect("bring-up");
    dev.tear_down_channel().expect("tear-down");

    {
        let state = state.lock().unwrap();
        assert_eq!(
            events_tail(&state.events, 9),
            vec![
                "control:schedule:0".to_string(),
                "uvm:unregister_channel:0x18".to_string(),
                format!("uvm:free:{MOCK_VA_BASE:#x}"),
                "free:0x13".to_string(),
                "free:0x15".to_string(),
                "free:0x19".to_string(),
                "free:0x18".to_string(),
                "free:0x17".to_string(),
                "free:0x16".to_string(),
            ],
            "schedule off, UVM unregister, arena, then the RM objects in reverse"
        );
        assert!(state.registered_channels.is_empty());
        assert_eq!(state.gpfifo_schedules, vec![true, false]);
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
        vec![13, 12, UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD],
        "arena then usermode mapping fds close with their unmaps"
    );
    assert_eq!(binding.token, 0x5150);
}

#[test]
fn ctx_size_failure_poisons_the_session_without_cleanup() {
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().fail_ctx_size_status = Some(0x57);
    let error = dev.bring_up_channel().unwrap_err();
    assert!(matches!(
        error,
        VendorError::Hardware("get ctx buffer size", 0x57)
    ));
    {
        let state = state.lock().unwrap();
        assert!(
            state.events.last().unwrap().starts_with("control:ctx_size"),
            "no cleanup ioctl after poisoning"
        );
        assert_eq!(state.freed, vec![], "no cleanup ioctl after the failure");
        assert!(state.registered_channels.is_empty());
    }
    let calls_before = state.lock().unwrap().calls.len();
    drop(dev);
    let state = state.lock().unwrap();
    assert_eq!(
        state.calls.len(),
        calls_before,
        "poisoned: no further ioctl"
    );
    // The USERMODE mapping descriptor outlives the poisoned session and
    // closes with the process, like every other poisoned-path resource.
    assert_eq!(state.closed, vec![UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD]);
}

#[test]
fn dirty_usermode_refuses_bringup_and_rolls_back() {
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().dirty_usermode = true;
    let error = dev.bring_up_channel().unwrap_err();
    assert!(matches!(
        error,
        VendorError::Internal("USERMODE mapping is not empty after creation")
    ));
    {
        let state = state.lock().unwrap();
        // Not poisoned: the abort path ran. Only the usermode object was
        // acquired, so only it gets freed.
        assert_eq!(
            events_tail(&state.events, 2),
            vec!["alloc:0xc461:0x15".to_string(), "free:0x15".to_string()]
        );
        assert_eq!(state.freed.len(), 1);
    }
    drop(dev);
    let state = state.lock().unwrap();
    assert_eq!(
        state.closed,
        vec![12, UVM_MM_FD, UVM_FD, DEV_FD, CTL_FD],
        "the rolled-back usermode mapping closes cleanly"
    );
}

#[test]
fn register_channel_failure_poisons_after_registration_attempt() {
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().fail_register_channel_status = Some(0x57);
    let error = dev.bring_up_channel().unwrap_err();
    assert!(matches!(
        error,
        VendorError::Hardware("uvm register channel", 0x57)
    ));
    {
        let state = state.lock().unwrap();
        assert!(state.registered_channels.is_empty(), "mock rejected it");
        assert!(
            state
                .events
                .last()
                .unwrap()
                .starts_with("uvm:register_channel"),
            "no cleanup ioctl after poisoning"
        );
    }
    drop(dev);
}

#[test]
fn region_length_rounds_the_reported_total_to_two_mib() {
    // Exact multiple: unchanged.
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().ctx_buffer_size = 2 * 1024 * 1024;
    let binding = dev.bring_up_channel().expect("bring-up");
    assert_eq!(binding.region_length, 2 * 1024 * 1024);
    drop(dev);

    // Tiny total: one 2 MiB slot.
    let (mut dev, state) = uvm_device();
    state.lock().unwrap().ctx_buffer_size = 4096;
    let binding = dev.bring_up_channel().expect("bring-up");
    assert_eq!(binding.region_length, 2 * 1024 * 1024);
    assert_eq!(binding.region_base, REGION_BASE);
    drop(dev);

    // The default probe value: 30 slots.
    let (dev, _state) = uvm_device();
    assert_eq!(CTX_TOTAL, 62_078_976);
    assert_eq!(REGION_LENGTH, 30 * 2 * 1024 * 1024);
    drop(dev);
}
