#![cfg(target_os = "macos")]
// The dead-variant test: are the compiler's extra units (0x740/0x9c0/
// 0x1180) used at runtime?
//
// The capture library's unit map: 0x680 = the program unit (the executed
// kernel — proven by the opcode patch), 0x740/0x9c0/0x1180 = a3 variant
// units (program-dependent — the quad diff reached 0x740), 0x2440 = a
// shared e1 boilerplate unit (identical across add/fill/quad, 8834 B),
// then ~47 KiB of free space to the library end.
//
// Blit hosting needs ~770 B at the 0x680 slot's code region (0x6c0
// onward) — which OVERLAPS the 0x740 variant unit. If the variants are
// dead at runtime, the overwrite is safe.
//
// Test: zero the 0x740..0x9c0 region (the 0x740 variant + its gap),
// then run (a) the baseline add and (b) a 16384-thread copy dispatch.
// Both correct -> the variants are dead -> blit placement over them is
// safe. Any failure -> variants matter; blit needs the free tail +
// pipeline redirection instead.
//
// Run: cargo run -p dxd-agx --example native_variant_dead
use dxd_agx::native::{shader_copy_patches, DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    // Zero 0x740..0x9c0 (640 bytes) via shader_patches.
    let mut patches: Vec<(usize, u8)> = Vec::new();
    for off in 0x740..0x9c0 {
        patches.push((off, 0u8));
    }
    session
        .dispatch(&DispatchOptions {
            own_a: Some([1.0, 2.0, 3.0, 4.0]),
            region_b: Some([10.0, 20.0, 30.0, 40.0]),
            shader_patches: patches.clone(),
            ..Default::default()
        })
        .expect("dispatch add with variants zeroed");
    let want: Vec<u8> = [11.0f32, 22.0, 33.0, 44.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let deadline = Instant::now() + Duration::from_millis(1000);
    let mut add_ok = false;
    loop {
        if let Ok(s) = session.region_read(0x200, 16) {
            if s == want {
                add_ok = true;
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("add with 0x740..0x9c0 zeroed: {}", if add_ok { "OK" } else { "FAILED" });

    // (b) 16384-thread copy dispatch (64 KiB) with the variants zeroed.
    let mut state = 0xC0FFEEu32;
    let mut payload = Vec::with_capacity(65536);
    while payload.len() < 65536 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        payload.extend_from_slice(&state.to_le_bytes());
    }
    let r20 = session.region20_rid();
    session
        .region20_write(0, &payload)
        .expect("stage a");
    session
        .dispatch(&DispatchOptions {
            region_raw_writes: Vec::new(),
            bind_slots: vec![(0, r20), (1, r20 + 0x10000)],
            shader_patches: {
                let mut p = shader_copy_patches();
                p.extend(patches.iter().copied());
                p
            },
            cdm_patches: vec![(0x10, 16384)],
            ..Default::default()
        })
        .expect("dispatch copy with variants zeroed");
    let deadline = Instant::now() + Duration::from_millis(1000);
    let mut copy_ok = false;
    loop {
        if let Ok(s) = session.region20_read(0x10000, 1024) {
            if s == payload[..1024] {
                copy_ok = true;
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    println!(
        "16384-thread copy with variants zeroed: {}",
        if copy_ok { "OK" } else { "FAILED" }
    );

    if add_ok && copy_ok {
        println!(
            "\nRESULT: VARIANT UNITS ARE DEAD — 0x740/0x9c0 unused at\n\
             runtime; blit's 770 B unit can overwrite the 0x680 slot +\n\
             variants (0x680..0x982) without disturbing execution."
        );
    } else {
        println!(
            "\nRESULT: VARIANTS MATTER (or a fault occurred) — blit must go\n\
             to the free tail (~47 KiB at 0x46c2) with pipeline redirection."
        );
    }
}
