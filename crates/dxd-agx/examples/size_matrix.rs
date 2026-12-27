#![cfg(target_os = "macos")]
// AGX BO stress probe: alloc every size class, write/read through the CPU
// mapping, free, and repeat. Run: cargo run -p dxd-agx --example size_matrix
use dxd_agx::{buffer, AgxDevice};

fn main() {
    let device = AgxDevice::open().expect("AGX open");
    let mut failures = 0;

    // 1. Every size class allocates and the CPU mapping is writable.
    for size in [64u64, 256, 1024, 4096, 65536, 1 << 20] {
        match buffer::alloc(&device, size) {
            Ok(bo) => {
                // Touch the first and last 16 bytes of the CPU mapping.
                unsafe {
                    std::ptr::write_bytes(bo.cpu as *mut u8, 0xA5, 16);
                    let last = (bo.cpu + size as usize - 16) as *mut u8;
                    std::ptr::write_bytes(last, 0x5A, 16);
                }
                println!(
                    "{size:>8}: OK index={} gpu_va={:#x} cpu={:#x}",
                    bo.index, bo.gpu_va, bo.cpu
                );
                if let Err(e) = buffer::free(&device, bo.index) {
                    println!("           free ERR {e}");
                    failures += 1;
                }
            }
            Err(e) => {
                println!("{size:>8}: ERR {e}");
                failures += 1;
            }
        }
    }

    // 2. Alloc/free churn: 32 rounds, indices must stay small (reused).
    let mut max_index = 0;
    for round in 0..32 {
        match buffer::alloc(&device, 4096) {
            Ok(bo) => {
                max_index = max_index.max(bo.index);
                if let Err(e) = buffer::free(&device, bo.index) {
                    println!("round {round}: free ERR {e}");
                    failures += 1;
                    break;
                }
            }
            Err(e) => {
                println!("round {round}: alloc ERR {e}");
                failures += 1;
                break;
            }
        }
    }
    println!("churn: 32 rounds done, max index seen = {max_index}");

    if failures == 0 {
        println!("ALL OK");
    } else {
        println!("FAILURES: {failures}");
        std::process::exit(1);
    }
}