//! Hardware smoke test for the native NVIDIA RM layer.
//!
//! Ignored by default. Run on a Linux host with the NVIDIA open kernel
//! modules loaded:
//!
//!   cargo test -p dxd-linux --test nvidia_hw -- --ignored --nocapture
//!
//! It exercises only the RM identity / system-memory path (card info,
//! client/device/subdevice allocation, system memory alloc, per-mapping
//! CPU map, transfers, unmap, free). No GPU engine work is submitted, so
//! it cannot hang the card.

use dxd_linux::nvidia::NvidiaM1l;
use dxd_linux::vendor::VendorDevice;

#[test]
#[ignore = "requires /dev/nvidiactl + /dev/nvidiaN on a Linux host"]
fn rm_session_alloc_map_roundtrip() {
    let node = dxd_linux::detect()
        .into_iter()
        .find(|(_, vendor)| *vendor == dxd_linux::DetectedVendor::Nvidia)
        .map(|(node, _)| node)
        .unwrap_or_else(|| "/dev/nvidia0".to_string());
    let mut dev = NvidiaM1l::open(&node).expect("open NVIDIA RM session");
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
    dev.download(&mem, &mut back).expect("download while mapped");
    assert_eq!(back, pattern);

    dev.unmap_cpu(&mut mem).expect("unmap_cpu");
    assert!(mem.cpu_ptr.is_none());

    let mut back2 = vec![0u8; 8192];
    dev.download(&mem, &mut back2).expect("download via temp map");
    assert_eq!(back2, pattern, "contents persist across remap");

    dev.free_gpu(&mem).expect("free_gpu");
    println!("RM session alloc/map/upload/download/free: OK");
}
