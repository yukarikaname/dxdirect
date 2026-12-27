#![cfg(target_os = "macos")]
// The copy kernel's thread ceiling.
//
// The add kernel was proven to 8192 threads (32 KiB) — but that ceiling
// was measured with the b-slot bug in the picture (b reads scaling with
// threads). The transplanted m6_copy kernel has NO b read: load slot 0,
// store slot 1. This probe finds its real ceiling.
//
// Unified cross-region layout (bindings may span resources — W2 already
// does): a = region #2 + 0 (staged via region_raw_writes, applied after
// the per-dispatch reset), dst = region20 + 0 (persistent; the kernel
// overwrites every byte). Both regions are 128 KiB, so the ceiling is
// 32768 threads (128 KiB) if the kernel/hardware allows it.
//
// Payload: LCG bytes — the copy kernel is bit-exact for arbitrary bytes.
// Local (+0x1c) held at the captured 4 where possible; DEAD cases retry
// with scaled local (group-count effects were ruled out for the add
// kernel, but the copy body is a different encoding).
//
// Run: cargo run -p dxd-agx --example native_copy_threads
use dxd_agx::native::{shader_copy_patches, DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    let r20 = session.region20_rid();
    println!("region20 rid = {r20:#x}");

    let cases: Vec<(u32, u32)> = vec![
        (2048, 4),    // 8 KiB — the backend's current chunk
        (8192, 4),    // 32 KiB — the add kernel's proven ceiling
        (16384, 4),   // 64 KiB
        (32768, 4),   // 128 KiB — the layout maximum
        (32768, 16),  // retry with scaled local
        (16384, 64),  // retry
        (65536, 4),   // beyond the layout (a alone would need 256 KiB)
    ];
    for &(threads, local) in &cases {
        let bytes = (threads as usize) * 4;
        if bytes > 0x20000 {
            println!("threads={threads:>6} local={local:>3} ({bytes:>8} B): SKIP (layout max 128 KiB)");
            continue;
        }
        let mut state = 0x1234_5678u32 ^ (threads as u32);
        let mut payload = Vec::with_capacity(bytes);
        while payload.len() < bytes {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.extend_from_slice(&state.to_le_bytes());
        }
        payload.truncate(bytes);

        let t0 = Instant::now();
        session
            .dispatch(&DispatchOptions {
                region_raw_writes: vec![(0, payload.clone())],
                bind_slots: vec![(0, NativeSession::REGION_RID), (1, r20)],
                shader_patches: shader_copy_patches(),
                cdm_patches: vec![(0x10, threads), (0x1c, local)],
                ..Default::default()
            })
            .expect("dispatch");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut ok = false;
        loop {
            if let Ok(got) = session.region20_read(0, bytes) {
                if got == payload {
                    ok = true;
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "threads={threads:>6} local={local:>3} ({bytes:>8} B): {}  ({ms:.1} ms, {:.0} MB/s)",
            if ok { "OK" } else { "DEAD" },
            bytes as f64 / ms / 1e6 * 1000.0,
        );
    }
}
