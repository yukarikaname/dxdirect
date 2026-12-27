#![cfg(target_os = "macos")]
// The in-flight binding-race discriminator.
//
// The pipelined copy backend (v4) fails on multi-chunk copies: single
// chunk works, 13+ chunks fall back. Hypothesis: dispatch k+1's table
// restore + bind redirect (CPU-side, ~27 us after dispatch k's submit)
// lands BEFORE job k's GPU-side execution reads the binding table —
// job k then resolves k+1's (or the captured) bindings and writes the
// wrong dst, so chunk k's dst never fills.
//
// Test: two jobs back-to-back with DIFFERENT bindings and patterns, no
// poll between them. If both dsts come back with their own pattern, the
// kext snapshots bindings at submit (hypothesis dead — look elsewhere).
// If either dst is corrupted/empty, the race is real and the pipeline
// needs per-session isolation (the pool design).
//
// Run: cargo run -p dxd-agx --example native_copy_race
use dxd_agx::native::{shader_copy_patches, DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

const BYTES: usize = 4096;

fn pattern(seed: u32) -> Vec<u8> {
    let mut state = seed;
    let mut v = Vec::with_capacity(BYTES);
    while v.len() < BYTES {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        v.extend_from_slice(&state.to_le_bytes());
    }
    v.truncate(BYTES);
    v
}

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    let r20 = session.region20_rid();
    println!("region20 rid = {r20:#x}");

    let pat_a = pattern(0x1111_1111);
    let pat_b = pattern(0x2222_2222);
    // Slot A: a @ r20+0x0, dst @ r20+0x1000. Slot B: a @ r20+0x2000, dst @ r20+0x3000.
    let dispatch = |session: &mut NativeSession, a_off: usize, d_off: usize, pat: &[u8]| {
        session
            .region20_write(a_off, pat)
            .expect("stage a");
        session
            .dispatch(&DispatchOptions {
                bind_slots: vec![
                    (0, r20 + a_off as u32),
                    (1, r20 + d_off as u32),
                ],
                shader_patches: shader_copy_patches(),
                cdm_patches: vec![(0x10, (BYTES / 4) as u32)],
                ..Default::default()
            })
            .expect("dispatch");
    };

    // Job A: submit, do NOT wait.
    dispatch(&mut session, 0x0, 0x1000, &pat_a);
    // Job B immediately after (the race window: B's restore+redirect lands
    // while A may still be queued/running).
    dispatch(&mut session, 0x2000, 0x3000, &pat_b);

    let poll = |session: &mut NativeSession, off: usize, want: &[u8]| -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            if let Ok(s) = session.region20_read(off, want.len()) {
                if s == want {
                    return s;
                }
            }
            if Instant::now() >= deadline {
                return session.region20_read(off, want.len()).unwrap_or_default();
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    };

    let got_a = poll(&mut session, 0x1000, &pat_a);
    let got_b = poll(&mut session, 0x3000, &pat_b);
    let a_ok = got_a == pat_a;
    let b_ok = got_b == pat_b;
    println!(
        "job A (submitted first):  dst {} (want pattern A)",
        if a_ok { "== A OK" } else { "MISMATCH/CORRUPT" }
    );
    println!(
        "job B (submitted second): dst {} (want pattern B)",
        if b_ok { "== B OK" } else { "MISMATCH/CORRUPT" }
    );

    // Diagnostic: what DID dst A receive?
    if !a_ok {
        let head: Vec<String> = got_a[..16.min(got_a.len())]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let is_b = got_a == pat_b;
        println!("  dst A head: {}  (is pattern B: {})", head.join(" "), is_b);
    }

    if a_ok && b_ok {
        println!(
            "\nRESULT: NO BINDING RACE — the kext snapshots bindings at\n\
             submit; the pipeline failure lies elsewhere."
        );
    } else {
        println!(
            "\nRESULT: RACE CONFIRMED — in-flight jobs read the live binding\n\
             table; dispatch k+1's restore/redirect corrupts job k. The\n\
             pipeline needs per-session isolation (N sessions, N tables)."
        );
    }
}
