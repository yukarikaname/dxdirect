#![cfg(target_os = "macos")]
// Probe: 40 consecutive window-0 copy dispatches (dst advancing 0x400 each)
// — isolates "queue depth ~24" from "offset 0x8000 special". Each dispatch:
// stage 1 KiB at region+0x1000, bind slot0->0x31000 slot2->0x2000+i*0x400,
// 256 threads, poll the dst slice.
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::Duration;

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    // Backend-exact payload: per-chunk slices of (i as f32 % 251.0) —
    // replicates the 200 KiB test's data exactly.
    let full: Vec<u8> = (0..200 * 1024u64 / 4)
        .flat_map(|i| (i as f32 % 251.0).to_le_bytes())
        .collect();
    let mut first_fail = None;
    for i in 0..40u32 {
        let dst_off = 0x2000 + (i as usize) * 0x400;
        let payload = &full[i as usize * 1024..(i as usize + 1) * 1024];
        session
            .dispatch(&DispatchOptions {
                region_raw_writes: vec![
                    // Zero the FULL b-read area (region+0x100..0x500 = 256
                    // floats): region_b only covers 4 floats, and the
                    // captured argument-buffer data beyond (stray denormal
                    // at region+0x30C) breaks any chunk whose a[i] is 0.0.
                    (0x100, vec![0u8; 1024]),
                    (0x1000, payload.to_vec()),
                ],
                bind_slots: vec![(0, 0x31000), (2, 0x30000 + dst_off as u32)],
                cdm_patches: vec![(0x10, 256)],
                ..Default::default()
            })
            .expect("dispatch");
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        let mut ok = false;
        loop {
            if let Ok(got) = session.region_read(dst_off, payload.len()) {
                if got == payload { ok = true; break; }
            }
            if std::time::Instant::now() >= deadline { break; }
            std::thread::sleep(Duration::from_millis(2));
        }
        if !ok && first_fail.is_none() {
            first_fail = Some(i);
            // Full-dst diagnosis at timeout: how much matches?
            let dump = session.region_read(dst_off, payload.len()).unwrap_or_default();
            let mism = (0..payload.len()).filter(|&j| dump[j] != payload[j]).count();
            let pos = (0..payload.len()).position(|j| dump[j] != payload[j]);
            println!("    timeout dump: {mism}/{} bytes mismatch, first at {:?}", payload.len(), pos);
            if let Some(pos) = pos {
                let lo = pos.saturating_sub(8);
                let df: Vec<f32> = dump[lo..pos + 16].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                let pf: Vec<f32> = payload[lo..pos + 16].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                println!("      dst:      {df:?}");
                println!("      expected: {pf:?}");
            }
        }
        println!("dispatch {i:>2} dst={dst_off:#07x}: {}", if ok { "OK" } else { "TIMEOUT" });
    }
    println!("first failure: {:?}", first_fail);
    // Late-execution check: does dst 0x8000 hold chunk 24's data now?
    let late = session.region_read(0x8000, 1024).unwrap_or_default();
    let chunk24 = &full[24 * 1024..25 * 1024];
    println!("late check dst 0x8000 == chunk24: {}", late == chunk24);
    if late != chunk24 {
        // Find the first divergence and dump around it.
        let pos = (0..1024).position(|j| late[j] != chunk24[j]).unwrap_or(1024);
        println!("divergence at byte {pos} (float {})", pos / 4);
        let lf: Vec<f32> = late[pos.saturating_sub(8)..pos + 16]
            .chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        let cf: Vec<f32> = chunk24[pos.saturating_sub(8)..pos + 16]
            .chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        println!("  late:      {lf:?}");
        println!("  expected:  {cf:?}");
        // Also compare late against chunk 23 (stale-src hypothesis).
        let chunk23 = &full[23 * 1024..24 * 1024];
        println!("  late == chunk23: {}", late == chunk23);
        let chunk25 = &full[25 * 1024..26 * 1024];
        println!("  late == chunk25: {}", late == chunk25);
    }
}