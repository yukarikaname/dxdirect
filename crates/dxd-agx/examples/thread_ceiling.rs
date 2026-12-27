#![cfg(target_os = "macos")]
// Probe: the max working dispatch size per native copy.
//
// Phase 1 found: 256 threads OK, 512+ DEAD — but those DEAD results were
// CONTAMINATED by the b-slot bug: threads > 256 read b[i] past the 1 KiB
// zeroed area (captured argument-buffer garbage; any large garbage float
// breaks the a+0 equality even when the kernel ran fine). Phase 3 uses a
// clean layout: b redirected to its own zeroed area at region+0x12000,
// fully zeroed for the thread count, no overlap with a (0x1000) or dst.
//
// Layout (threads*4 = bytes):
//   a:   region+0x1000               (staged)
//   dst: region+0x1000+bytes         (kernel writes)
//   b:   region+0x12000              (zeroed; slot 1 -> 0x30000+0x12000)
// Max case 8192 threads (32 KiB): a 0x1000..0x9000, dst 0x9000..0x11000,
// b 0x12000..0x1A000 — all inside the 128 KiB region, no overlap.
//
// Run: cargo run -p dxd-agx --example thread_ceiling
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::Duration;

const B_OFF: usize = 0x12000;

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    // Phase 3: groups held at 64 (local scaled) — all OK to 8192.
    // Phase 4: the CAPTURED local word (4) at large thread counts (up to
    // 2048 groups) — also all OK. The group count does not matter; the
    // backend needs no +0x1c patch.
    let cases: Vec<(u32, u32)> = vec![
        (256, 4),
        (512, 8),
        (1024, 16),
        (2048, 32),
        (4096, 64),
        (8192, 128),
        (2048, 4),
        (4096, 4),
        (8192, 4),
    ];
    for &(threads, local) in &cases {
        let bytes = (threads as usize) * 4;
        let dst_off = 0x1000 + bytes;
        if dst_off + bytes > 0x12000 || B_OFF + bytes > 0x20000 {
            println!("threads={threads} local={local}: SKIP (layout does not fit)");
            continue;
        }
        // Float-safe pattern: i as f32 (normal floats, exact under +0.0).
        let payload: Vec<u8> = (0..threads)
            .flat_map(|i| (i as f32).to_le_bytes())
            .collect();
        let b_zero = vec![0u8; bytes];
        session
            .dispatch(&DispatchOptions {
                region_raw_writes: vec![
                    (B_OFF, b_zero),
                    (0x1000, payload.clone()),
                ],
                bind_slots: vec![
                    (0, 0x30000 + 0x1000),
                    (1, 0x30000 + B_OFF as u32),
                    (2, 0x30000 + dst_off as u32),
                ],
                cdm_patches: vec![(0x10, threads), (0x1c, local)],
                ..Default::default()
            })
            .expect("dispatch");
        // The kernel writes slot 2 (out) at region+dst_off; poll it.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut ok = false;
        loop {
            if let Ok(got) = session.region_read(dst_off, bytes) {
                if got == payload { ok = true; break; }
            }
            if std::time::Instant::now() >= deadline { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        println!(
            "threads={threads:>6} local={local:>4} groups={:>4} ({bytes:>7} B): {}",
            threads / local,
            if ok { "OK" } else { "DEAD" }
        );
    }
}