#![cfg(target_os = "macos")]
// Diagnostic: the exact window-1 dispatch the backend's 200 KiB copy runs
// (stage region20+0x1000, bind slot0 -> 0x59000, slot2 -> 0x5A000, b=0,
// 256 threads), then poll region20+0x2000. Tells us whether a region20
// WRITE binding works at all.
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::Duration;

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    println!(
        "region20: live={:#x} rid={:#x} size={:#x}",
        session.region20_live(),
        session.region20_rid(),
        session.region20_size()
    );

    // Control: window-0 style dispatch (region #2) — must work.
    let payload: Vec<u8> = (0..256u32).flat_map(|i| (i as f32).to_le_bytes()).collect();
    session
        .dispatch(&DispatchOptions {
            region_raw_writes: vec![(0x1000, payload.clone())],
            region_b: Some([0.0, 0.0, 0.0, 0.0]),
            bind_slots: vec![(0, 0x31000), (2, 0x32000)],
            cdm_patches: vec![(0x10, 256)],
            ..Default::default()
        })
        .expect("d0");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut ok0 = false;
    loop {
        if let Ok(got) = session.region_read(0x2000, payload.len()) {
            if got == payload { ok0 = true; break; }
        }
        if std::time::Instant::now() >= deadline { break; }
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("[control region2] out@0x2000 == payload: {ok0}");

    // Window-1 style: stage into region20, bindings at 0x58000 offsets.
    let r20 = session.region20_rid();
    session.region20_write(0x1000, &payload).expect("stage r20");
    session
        .dispatch(&DispatchOptions {
            region_b: Some([0.0, 0.0, 0.0, 0.0]),
            bind_slots: vec![(0, r20 + 0x1000), (2, r20 + 0x2000)],
            cdm_patches: vec![(0x10, 256)],
            ..Default::default()
        })
        .expect("d1");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut ok1 = false;
    loop {
        if let Ok(got) = session.region20_read(0x2000, payload.len()) {
            if got == payload { ok1 = true; break; }
        }
        if std::time::Instant::now() >= deadline { break; }
        std::thread::sleep(Duration::from_millis(5));
    }
    let after = session.region20_read(0x2000, 16).unwrap_or_default();
    let floats: Vec<f32> = after.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    println!("[region20 write] out@r20+0x2000 == payload: {ok1} (first floats {floats:?})");

    // Also: does region20 still hold the STAGED src (read binding intact)?
    let src_back = session.region20_read(0x1000, 16).unwrap_or_default();
    let src_floats: Vec<f32> = src_back.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    println!("[region20 src] r20+0x1000 after dispatch: {src_floats:?}");
}