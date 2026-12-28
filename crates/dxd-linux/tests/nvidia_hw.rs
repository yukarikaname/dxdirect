//! Hardware smoke tests for the native NVIDIA RM/UVM layer.
//!
//! Ignored by default. Run on a Linux host with the NVIDIA open kernel
//! modules loaded:
//!
//!   cargo test -p dxd-linux --test nvidia_hw -- --ignored --nocapture
//!
//! No test touches a shader/graphics engine: the bring-up tests publish
//! nothing, and the submission smoke publishes a host-only semaphore
//! release (MEMBAR + L2 invalidate + 32-bit RELEASE), so they cannot
//! corrupt GPU state. They exercise the identity / system-memory / UVM
//! GPU-VA / channel / submission-spine path only.

use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::nvidia::channel;
use dxd_linux::vendor::VendorDevice;
use std::time::Duration;

fn open_nvidia() -> NvidiaM1l {
    let node = dxd_linux::detect()
        .into_iter()
        .find(|(_, vendor)| *vendor == dxd_linux::DetectedVendor::Nvidia)
        .map(|(node, _)| node)
        .unwrap_or_else(|| "/dev/nvidia0".to_string());
    NvidiaM1l::open(&node).expect("open NVIDIA RM+UVM session")
}

#[test]
#[ignore = "requires /dev/nvidiactl + /dev/nvidiaN + /dev/nvidia-uvm on a Linux host"]
fn rm_session_alloc_map_roundtrip() {
    let mut dev = open_nvidia();
    println!("device: {} card: {:?}", dev.device_name(), dev.card());

    let mut mem = dev.alloc_gpu(8192).expect("alloc_gpu");
    println!(
        "alloc: handle={:#x} size={} gpu_va={:#x}",
        mem.handle, mem.size, mem.gpu_va
    );

    dev.map_cpu(&mut mem).expect("map_cpu");
    let ptr = mem.cpu_ptr.expect("mapped pointer");
    println!("map: base={ptr:p}");
    let pattern: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    // SAFETY: the mapping covers 8192 bytes and is exclusively ours.
    unsafe {
        std::ptr::copy_nonoverlapping(pattern.as_ptr(), ptr, pattern.len());
    }
    let mut back = vec![0u8; 8192];
    dev.download(&mem, &mut back)
        .expect("download while mapped");
    assert_eq!(back, pattern);

    dev.unmap_cpu(&mut mem).expect("unmap_cpu");
    assert!(mem.cpu_ptr.is_none());

    let mut back2 = vec![0u8; 8192];
    dev.download(&mem, &mut back2)
        .expect("download via temp map");
    assert_eq!(back2, pattern, "contents persist across remap");

    dev.free_gpu(&mem).expect("free_gpu");
    println!("RM/UVM session alloc/map/upload/download/free: OK");
}

#[test]
#[ignore = "requires /dev/nvidiactl + /dev/nvidiaN + /dev/nvidia-uvm on a Linux host"]
fn uvm_gpu_va_external_allocation_roundtrip() {
    let mut dev = open_nvidia();
    println!("device: {} card: {:?}", dev.device_name(), dev.card());

    let mut a = dev.alloc_gpu(8192).expect("alloc_gpu a");
    let b = dev.alloc_gpu(65536).expect("alloc_gpu b");
    println!(
        "alloc a: handle={:#x} size={} gpu_va={:#x}",
        a.handle, a.size, a.gpu_va
    );
    println!(
        "alloc b: handle={:#x} size={} gpu_va={:#x}",
        b.handle, b.size, b.gpu_va
    );
    assert_ne!(a.gpu_va, 0, "UVM must return a non-zero GPU VA");
    assert_ne!(b.gpu_va, 0, "UVM must return a non-zero GPU VA");
    assert!(
        b.gpu_va >= a.gpu_va + a.size,
        "GPU VA slots must not overlap"
    );

    let payload: Vec<u8> = (0..8192u32).map(|i| (i % 239) as u8).collect();
    dev.upload(&mut a, &payload).expect("upload a");
    let mut back = vec![0u8; 8192];
    dev.download(&a, &mut back).expect("download a");
    assert_eq!(back, payload);

    let other: Vec<u8> = (0..65536u32).map(|i| (i % 17) as u8).collect();
    let mut b = b;
    dev.upload(&mut b, &other).expect("upload b");
    let mut back_b = vec![0u8; 65536];
    dev.download(&b, &mut back_b).expect("download b");
    assert_eq!(back_b, other, "allocations map to distinct external ranges");

    dev.free_gpu(&a).expect("free a");
    dev.free_gpu(&b).expect("free b");
    drop(dev);
    println!("UVM GPU VA external allocation roundtrip: OK");
}

#[test]
#[ignore = "requires /dev/nvidiactl + /dev/nvidiaN + /dev/nvidia-uvm on a Linux host"]
fn channel_bringup_smoke() {
    let mut dev = open_nvidia();
    println!("device: {} card: {:?}", dev.device_name(), dev.card());

    // Full proven channel profile: USERMODE + TSG + context share +
    // channel + compute GR + ctx region + token + schedule enable. No
    // work is published (no GPPut/doorbell writes), so this cannot hang
    // the card.
    let binding = dev.bring_up_channel().expect("channel bring-up");
    println!(
        "channel: usermode={:#x} tsg={:#x} ctx={:#x} chan={:#x} compute={:#x}",
        binding.h_usermode, binding.h_tsg, binding.h_context, binding.h_channel, binding.h_compute
    );
    println!(
        "usermode: base={:#x} doorbell={:#x}",
        binding.usermode_base, binding.doorbell
    );
    println!(
        "arena: handle={:#x} gpu_va={:#x} ring={:#x}",
        binding.arena_handle, binding.arena_gpu_va, binding.ring_gpu_va
    );
    println!(
        "region: base={:#x} length={} token={:#x}",
        binding.region_base, binding.region_length, binding.token
    );
    assert_ne!(
        binding.token, 0,
        "RM must return a non-zero work submit token"
    );
    assert!(binding.region_length >= 2 * 1024 * 1024);
    assert_eq!(binding.region_length % (2 * 1024 * 1024), 0);

    // The freshly mapped USERD must read as empty.
    // SAFETY: the usermode mapping covers NV_USERMODE_SIZE bytes.
    let userd = unsafe { &*(binding.usermode_base as *const channel::Nvc56fControl) };
    assert_eq!(
        (userd.gp_get, userd.gp_put),
        (0, 0),
        "RM must zero USERD on channel creation"
    );

    dev.tear_down_channel().expect("channel tear-down");
    println!("channel bring-up/teardown: OK");
}

#[test]
#[ignore = "requires /dev/nvidiactl + /dev/nvidiaN + /dev/nvidia-uvm on a Linux host"]
fn semaphore_release_submission_smoke() {
    let mut dev = open_nvidia();
    println!("device: {} card: {:?}", dev.device_name(), dev.card());

    let binding = dev.bring_up_channel().expect("channel bring-up");
    // Host-only pushbuffer: MEMBAR barrier, L2->sysmem invalidate, then a
    // 32-bit semaphore RELEASE with WFI. The GPU writes the sentinel into
    // the arena completion slot when the flight retires; no shader engine
    // is touched.
    const SIGNAL: u32 = 0xc0ffee02;
    dev.publish_semaphore_release(SIGNAL)
        .expect("semaphore release publication");
    println!(
        "published: ring={:#x} put=1 doorbell={:#x} token={:#x}",
        binding.ring_gpu_va, binding.doorbell, binding.token
    );

    // Sparse-poll completion (the reference profile uses a 1 s budget).
    dev.wait_completion(Duration::from_secs(1))
        .expect("semaphore completion");

    // Diagnostics only: GSP-RM updates GPGet/GPPut lazily, so neither is
    // asserted here — the semaphore slot is the completion signal.
    // SAFETY: the arena mapping covers the USERD for the channel lifetime.
    let userd: &[u32; 2] = unsafe {
        &*((binding.arena_cpu_base as *const u8).add(512 + 0x88) as *const [u32; 2])
    };
    println!(
        "completed: GPGet={} GPPut={} (lazy USERD update)",
        userd[0], userd[1]
    );

    dev.tear_down_channel().expect("channel tear-down");
    println!("semaphore release submission/completion: OK");
}
