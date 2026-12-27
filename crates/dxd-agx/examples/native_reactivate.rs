#![cfg(target_os = "macos")]
// Probe: does re-issuing queue activation (0x1c) re-snapshot the kext's
// binding domain — making LATE-created resources bindable?
//
// Background: post-setup clones get fresh rids that resolve to nothing at
// dispatch (the GPU reads zeros). If activation snapshots the binding
// domain, then clone -> reactivate -> redirect should make the clone's
// rid resolve.
//
// Staged on purpose: each step must pass before the next runs (a faulted
// dispatch poisons the native path for ~minutes).
//   1. baseline add (control)            -> {11,22,33,44}
//   2. late clone region + pattern       -> CPU readback
//   3. reactivate (0x1c [1,1])           -> rc
//   4. baseline add again                -> {11,22,33,44}  (reactivation safety)
//   5. redirect slot 1 -> clone rid      -> {101,202,303,404}  (bindability!)
//
// Run: cargo run -p dxd-agx --example native_reactivate
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::Duration;

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn f32_bytes(vals: &[f32; 4]) -> Vec<u8> {
    vals.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    // 1. Control baseline.
    session.dispatch(&DispatchOptions::default()).expect("d1");
    let base = f32_bytes(&[11.0, 22.0, 33.0, 44.0]);
    let ok = session.poll_output(&base, Duration::from_secs(5)).unwrap();
    println!("[1] baseline add: {}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        println!("    control failed — aborting");
        return;
    }

    // 2. Late clone region + pattern at +0x1000.
    let out = session.clone_creation(2).expect("clone");
    let rid = (u64_at(&out, 0) & 0xFFFF_FFFF) as u32;
    let va = u64_at(&out, 8);
    let pattern = f32_bytes(&[100.0, 200.0, 300.0, 400.0]);
    unsafe {
        std::ptr::copy_nonoverlapping(pattern.as_ptr(), (va + 0x1000) as *mut u8, 16);
    }
    let back = unsafe {
        let mut b = vec![0u8; 16];
        std::ptr::copy_nonoverlapping((va + 0x1000) as *const u8, b.as_mut_ptr(), 16);
        b
    };
    println!("[2] late clone rid={rid:#x} va={va:#x} readback={:?}", floats(&back));

    // 3. Reactivate.
    match session.reactivate() {
        Ok(()) => println!("[3] reactivate: rc=0"),
        Err(e) => {
            println!("[3] reactivate FAILED: {e} — aborting");
            return;
        }
    }

    // 4. Baseline again (reactivation safety).
    session.dispatch(&DispatchOptions::default()).expect("d4");
    let ok4 = session.poll_output(&base, Duration::from_secs(5)).unwrap();
    println!("[4] baseline after reactivate: {}", if ok4 { "PASS" } else { "FAIL" });
    if !ok4 {
        println!("    reactivation broke the baseline — aborting (no risky step)");
        return;
    }

    // 5. The bindability question: redirect slot 1 (b) at the clone's rid.
    session
        .dispatch(&DispatchOptions {
            bind_slots: vec![(1, rid + 0x1000)],
            ..Default::default()
        })
        .expect("d5");
    let want = f32_bytes(&[101.0, 202.0, 303.0, 404.0]);
    let ok5 = session.poll_output(&want, Duration::from_secs(5)).unwrap();
    let actual = session.read_output(16).unwrap_or_default();
    if ok5 {
        println!("[5] PASS — reactivation made the LATE rid bindable!");
    } else {
        println!("[5] FAIL — GPU output {:?}", floats(&actual));
    }
}