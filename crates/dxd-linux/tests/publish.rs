//! Offline tests for the F1k submission spine: the host-only
//! semaphore-release publication (pushbuffer bytes, GPFIFO ring entry,
//! GPPut counter, doorbell) and the sparse-poll completion wait, all
//! against the scripted RM/UVM mock.

mod common;

use common::*;
use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::vendor::VendorError;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const H_DEVICE: u32 = 0x10;
const H_SUBDEVICE: u32 = 0x11;
const SIGNAL: u32 = 0xc0ffee01;
const TOKEN: u32 = 0x5150;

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

fn read_u32(base: u64, offset: u64) -> u32 {
    // SAFETY: the test owns the mock mappings at these fixed addresses.
    unsafe { std::ptr::read_volatile((base + offset) as *const u32) }
}

fn read_bytes(base: u64, offset: u64, len: usize) -> Vec<u8> {
    // SAFETY: the test owns the mock mappings at these fixed addresses.
    unsafe { std::slice::from_raw_parts((base + offset) as *const u8, len) }.to_vec()
}

fn write_u32(base: u64, offset: u64, value: u32) {
    // SAFETY: the test owns the mock mappings at these fixed addresses.
    unsafe { std::ptr::write_volatile((base + offset) as *mut u32, value) }
}

/// The arena layout used by the submission spine.
const PUSH_OFFSET: u64 = 2048;
const COMPLETION_OFFSET: u64 = 3072;
const USERD_OFFSET: u64 = 512;
const GP_PUT_OFFSET: u64 = 0x8c;
const DOORBELL_OFFSET: u64 = 0x90;

/// Golden pushbuffer for completion GPU VA 0x4000_0c00 and signal
/// 0xc0ffee01: MEMBAR barrier, L2->sysmem invalidate, 32-bit semaphore
/// RELEASE with WFI (headers 0x2001_000a..0x2001_001b, subchannel 0).
const GOLDEN_PUSH: [u8; 104] = [
    0x0a, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_A = 0
    0x0b, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_B = 0
    0x0c, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_C = SYS_MEMBAR
    0x0d, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x28, // MEM_OP_D = MEMBAR
    0x0a, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_A = 0
    0x0b, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_B = 0
    0x0c, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // MEM_OP_C = SYS_MEMBAR
    0x0d, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x70, // MEM_OP_D = L2_SYSMEM_INVALIDATE
    0x17, 0x00, 0x01, 0x20, 0x00, 0x0c, 0x00, 0x40, // SEM_ADDR_LO = va >> 2
    0x18, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // SEM_ADDR_HI = 0
    0x19, 0x00, 0x01, 0x20, 0x01, 0xee, 0xff, 0xc0, // SEM_PAYLOAD_LO = signal
    0x1a, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, // SEM_PAYLOAD_HI = 0
    0x1b, 0x00, 0x01, 0x20, 0x01, 0x00, 0x10, 0x00, // SEM_EXECUTE = RELEASE|WFI
];

/// Golden GPFIFO entry for pushbuffer GPU VA 0x4000_0800, 104 bytes.
const GOLDEN_ENTRY: [u8; 8] = [0x00, 0x08, 0x00, 0x40, 0x00, 0x68, 0x00, 0x00];

#[test]
fn publish_writes_the_proven_bytes() {
    let (mut dev, _state) = uvm_device();
    let binding = dev.bring_up_channel().expect("bring-up");
    // Mock GPU VAs: arena at 0x4000_0000; push at +2048, completion at
    // +3072.
    assert_eq!(binding.arena_gpu_va, MOCK_VA_BASE);

    // Zero signal is rejected before anything is written.
    let error = dev.publish_semaphore_release(0).unwrap_err();
    assert!(matches!(error, VendorError::InvalidArgument(_)));

    dev.publish_semaphore_release(SIGNAL).expect("publish");

    let arena = binding.arena_cpu_base;
    assert_eq!(
        read_bytes(arena, PUSH_OFFSET, 104),
        GOLDEN_PUSH,
        "pushbuffer bytes at the push slot"
    );
    assert_eq!(
        read_bytes(arena, 0, 8),
        GOLDEN_ENTRY,
        "GPFIFO ring entry 0 points at the pushbuffer"
    );
    assert_eq!(
        read_u32(arena, USERD_OFFSET + GP_PUT_OFFSET),
        1,
        "GPPut = 1 (entry units)"
    );
    assert_eq!(
        read_u32(arena, COMPLETION_OFFSET),
        0,
        "completion slot zeroed before publication"
    );
    assert_eq!(
        read_u32(binding.usermode_base, DOORBELL_OFFSET),
        TOKEN,
        "doorbell carries the work submit token"
    );

    // A second publication while one is in flight is refused.
    let error = dev.publish_semaphore_release(SIGNAL).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));

    dev.tear_down_channel().expect("tear-down");
}

#[test]
fn wait_completion_observes_the_signal_and_rolls_the_put_counter() {
    let (mut dev, _state) = uvm_device();
    let binding = dev.bring_up_channel().expect("bring-up");

    dev.publish_semaphore_release(SIGNAL).expect("publish 1");
    // Simulate the GPU retiring the flight: write the sentinel.
    write_u32(binding.arena_cpu_base, COMPLETION_OFFSET, SIGNAL);
    dev.wait_completion(Duration::from_secs(1))
        .expect("completion 1");

    // Second flight: GPPut advances to 2, completion re-arms to zero.
    dev.publish_semaphore_release(SIGNAL).expect("publish 2");
    assert_eq!(
        read_u32(binding.arena_cpu_base, USERD_OFFSET + GP_PUT_OFFSET),
        2,
        "GPPut is monotonic across flights"
    );
    assert_eq!(
        read_u32(binding.arena_cpu_base, COMPLETION_OFFSET),
        0,
        "completion slot re-armed"
    );
    write_u32(binding.arena_cpu_base, COMPLETION_OFFSET, SIGNAL);
    dev.wait_completion(Duration::from_secs(1))
        .expect("completion 2");

    // Waiting without a flight is refused.
    let error = dev.wait_completion(Duration::from_millis(10)).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));

    dev.tear_down_channel().expect("tear-down");
}

#[test]
fn completion_timeout_wedges_the_channel() {
    let (mut dev, _state) = uvm_device();
    let binding = dev.bring_up_channel().expect("bring-up");

    dev.publish_semaphore_release(SIGNAL).expect("publish");
    // No GPU ever signals: the wait must time out and wedge.
    let error = dev
        .wait_completion(Duration::from_millis(20))
        .expect_err("timeout");
    assert!(matches!(error, VendorError::Internal(_)));

    // A wedged channel refuses further submission (the GPU may still be
    // running), but teardown remains available.
    let error = dev.publish_semaphore_release(SIGNAL).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));
    dev.tear_down_channel().expect("tear-down");
}

#[test]
fn publish_requires_a_live_channel() {
    let (mut dev, _state) = uvm_device();
    let error = dev.publish_semaphore_release(SIGNAL).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));
    let error = dev.wait_completion(Duration::from_millis(10)).unwrap_err();
    assert!(matches!(error, VendorError::Internal(_)));
}

#[test]
fn publish_bytes_survive_remap_like_device_memory() {
    // The arena mapping is backed by persistent device memory in the
    // mock: unmap/remap preserves the published bytes, like real memory.
    let (mut dev, _state) = uvm_device();
    let binding = dev.bring_up_channel().expect("bring-up");
    dev.publish_semaphore_release(SIGNAL).expect("publish");
    let published = read_bytes(binding.arena_cpu_base, PUSH_OFFSET, 104);

    // Round-trip the arena through unmap/map via the vendor surface.
    use dxd_linux::vendor::{GpuMem, VendorDevice};
    let mut mem = GpuMem {
        handle: u64::from(binding.arena_handle),
        gpu_va: binding.arena_gpu_va,
        size: 4096,
        cpu_ptr: None,
    };
    dev.unmap_cpu(&mut mem).expect("unmap arena");
    dev.map_cpu(&mut mem).expect("map arena");
    // SAFETY: the remap covers the arena size.
    let remapped = unsafe {
        std::slice::from_raw_parts(
            mem.cpu_ptr.expect("mapped").add(PUSH_OFFSET as usize) as *const u8,
            104,
        )
    };
    assert_eq!(remapped, &published[..], "contents persist across remap");

    dev.tear_down_channel().expect("tear-down");
}
