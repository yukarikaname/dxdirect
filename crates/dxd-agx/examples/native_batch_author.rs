#![cfg(target_os = "macos")]
// Authoring probes: what do the 64 stream blocks' parameters control?
//
// The batch stream (m6_batch.cap MEM @0x104ec4000) is the m6_add stream's
// 192-byte command block repeated 64 times; the ONLY per-block difference
// is a u16 at +2 stepping 0x1ba0, 0x1bc0, ... (+0x20/dispatch). The
// expected output is the add result {11,22,33,44} repeated into 64
// consecutive 16-byte slots — so each dispatch writes one 16B slot and
// SOMETHING about the block selects which one.
//
// Experiments (each on a FRESH session — no cache doubts; the stream
// image is patched in the live mapping right after setup, before submit):
//
//   truncate  zero blocks 1..63        -> how many slots does ONE block write?
//   shift0    block0 +2 := 0x1bc0      -> does the write slot follow the field?
//   dup01     blocks 0..3 +2 := 0x1ba0 -> do four blocks collide on one slot?
//   skip1     zero block 1             -> is a hole left, or do blocks compact?
//   retarget  block0 +2 := 0x2380      -> field beyond the captured range:
//             (block 63's value)          slot 63 written by block 0?
//
// Run: cargo run -p dxd-agx --release --example native_batch_author -- [exp]
// (no arg = run all)
use dxd_agx::native_batch::BatchSession;
use std::time::{Duration, Instant};

const STREAM_CAPTURED: u64 = 0x104ec4000;
const BLOCK: usize = 192;
const NBLOCKS: usize = 64;
const FIELD_OFF: usize = 2; // the stepping u16

/// Live VA of the stream resource (from the session's mem targets).
fn stream_live(session: &BatchSession) -> u64 {
    session
        .mem_targets()
        .iter()
        .find(|(cap, _, _)| *cap == STREAM_CAPTURED)
        .map(|(_, live, _)| *live)
        .expect("stream resource not restored")
}

fn run_experiment(name: &str, patch: impl FnOnce(&mut [u8])) {
    let session = BatchSession::setup(false).expect("setup");
    let live = stream_live(&session);
    // SAFETY: the stream resource's live CPU mapping covers its 32 KiB.
    let mut image: Vec<u8> = unsafe {
        let mut v = vec![0u8; 32768];
        std::ptr::copy_nonoverlapping(live as *const u8, v.as_mut_ptr(), 32768);
        v
    };
    // sanity: block template as captured
    assert_eq!(&image[0..2], &[0x11, 0x05], "stream template mismatch");
    patch(&mut image);
    // SAFETY: same mapping; the kext reads the stream at dispatch time.
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), live as *mut u8, image.len());
    }
    let n = session.expected_len();
    session.zero_output(n).expect("zero");
    session.submit().expect("submit");
    let ok = session.verify(Duration::from_millis(500)).expect("verify");

    // Read the output window and summarize slots — POLL (cold machines
    // can take seconds to complete; a fixed short wait reads zeros).
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut written: Vec<usize> = Vec::new();
    loop {
        let slots = read_slots(&session, n);
        written = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.iter().any(|&b| b != 0))
            .map(|(i, _)| i)
            .collect();
        if !written.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let recs = session.drain_notifications_verbose();
    let statuses: Vec<u64> = recs.iter().map(|r| r.2).collect();
    println!(
        "{name:<9} exact-match={ok:<5} slots={:<3} {:<28} statuses={statuses:?}",
        written.len(),
        if written.len() > 12 {
            format!("{}..{}", written.first().unwrap(), written.last().unwrap())
        } else {
            format!("{written:?}")
        },
    );
}

/// Read all 16B output slots via the session's output mapping.
fn read_slots(session: &BatchSession, n: usize) -> Vec<Vec<u8>> {
    // BatchSession exposes the expected window through verify(); for the
    // probe we re-read through zero_output's mapping contract: use the
    // public readback by attempting verify against a candidate — instead,
    // simply read via the same pointer verify uses. BatchSession::verify
    // polls; here we want ONE snapshot. Add a snapshot accessor usage:
    // read through expected()... simplest correct route: the session's
    // output mapping is the region; use mem_targets to find the output
    // resource's live VA (captured 0x104e60200 is INSIDE region
    // 0x104e60000's mapping, so the region mapping covers it).
    let region = session
        .mem_targets()
        .iter()
        .find(|(cap, _, _)| *cap == 0x104e60000)
        .map(|(_, live, _)| *live)
        .expect("region not restored");
    // The expected output sits at region+0x200 (captured 0x104e60200).
    let out_at = region + 0x200;
    let mut slots = Vec::with_capacity(n / 16);
    // SAFETY: the region mapping covers >= 0x200 + n bytes.
    unsafe {
        for i in 0..n / 16 {
            let mut s = vec![0u8; 16];
            std::ptr::copy_nonoverlapping((out_at + i as u64 * 16) as *const u8, s.as_mut_ptr(), 16);
            slots.push(s);
        }
    }
    slots
}

fn set_field(image: &mut [u8], block: usize, value: u16) {
    let off = block * BLOCK + FIELD_OFF;
    image[off..off + 2].copy_from_slice(&value.to_le_bytes());
}

fn field(image: &[u8], block: usize) -> u16 {
    let off = block * BLOCK + FIELD_OFF;
    u16::from_le_bytes(image[off..off + 2].try_into().unwrap())
}

/// dxdirect-AUTHORED stream: N dispatches (not a replay of Metal's 64)
/// writing to a dxdirect-chosen ascending set of slots. The stream image
/// is built here — template block from the capture, fields per the proven
/// rule slot = (field - 0x1ba0) / 0x20, non-decreasing, in-range — and
/// pushed into the live stream mapping before one trap0 submit.
fn run_authored(slots: &[usize]) {
    let session = BatchSession::setup(false).expect("setup");
    let live = stream_live(&session);
    let mut image: Vec<u8> = unsafe {
        let mut v = vec![0u8; 32768];
        std::ptr::copy_nonoverlapping(live as *const u8, v.as_mut_ptr(), 32768);
        v
    };
    // Template = the captured block 0 (proven identical across the batch
    // capture's 64 blocks except the +2 field).
    let template: Vec<u8> = image[0..BLOCK].to_vec();
    // Zero everything, then lay down N authored blocks.
    image.iter_mut().for_each(|x| *x = 0);
    for (i, &slot) in slots.iter().enumerate() {
        let off = i * BLOCK;
        image[off..off + BLOCK].copy_from_slice(&template);
        set_field(&mut image, i, (0x1ba0 + 0x20 * slot as u32) as u16);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), live as *mut u8, image.len());
    }
    let n = session.expected_len();
    session.zero_output(n).expect("zero");
    session.submit().expect("submit");
    // Wait for the written slots to appear (the captured expected output
    // no longer applies — the authored stream writes a SUBSET with the
    // same 16 B values). Poll: all chosen slots == add pattern, others 0.
    let add16: Vec<u8> = {
        let mut v = Vec::with_capacity(16);
        for f in [11.0f32, 22.0, 33.0, 44.0] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut ok = false;
    let mut written: Vec<usize> = Vec::new();
    while Instant::now() < deadline {
        let slots_data = read_slots(&session, n);
        written = slots_data
            .iter()
            .enumerate()
            .filter(|(_, s)| **s == add16[..])
            .map(|(i, _)| i)
            .collect();
        let others_zero = slots_data
            .iter()
            .enumerate()
            .all(|(i, s)| written.contains(&i) || s.iter().all(|&b| b == 0));
        ok = written == slots && others_zero;
        if ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let recs = session.drain_notifications_verbose();
    let statuses: Vec<u64> = recs.iter().map(|r| r.2).collect();
    println!(
        "authored slots={slots:?} -> written={written:?} exact={ok} statuses={statuses:?}"
    );
}

/// Deep-batch mode: N > 64 blocks per trap0 using ONLY proven-safe
/// field patterns — a non-decreasing ramp over the in-range slots
/// (0x1ba0 + 0x20*i, i = 0..63), then HOLD blocks pinned at the max
/// in-range field (0x2380 = slot 63; equal-value repeats are proven
/// safe by dup01). Stream capacity: 32768 / 192 = 170 blocks max.
///
/// Observability: the ramp writes all 64 distinct slots bit-exact
/// (the captured expected output); the holds rewrite slot 63 with the
/// same bytes, so the output cannot distinguish "kext consumed all N"
/// from "kext stopped at 64" — the discriminating signals are the
/// SUBMIT cost (flat in N => per-dispatch CPU falls as 1/N) and the
/// tight-polled completion latency. Reported honestly as such.
fn run_deep(n: usize) {
    let session = BatchSession::setup(false).expect("setup");
    let live = stream_live(&session);
    let mut image: Vec<u8> = unsafe {
        let mut v = vec![0u8; 32768];
        std::ptr::copy_nonoverlapping(live as *const u8, v.as_mut_ptr(), 32768);
        v
    };
    let template: Vec<u8> = image[0..BLOCK].to_vec();
    image.iter_mut().for_each(|x| *x = 0);
    let max_blocks = 32768 / BLOCK;
    let n = n.min(max_blocks);
    for i in 0..n {
        let slot = i.min(63); // ramp over distinct slots, then hold at 63
        let off = i * BLOCK;
        image[off..off + BLOCK].copy_from_slice(&template);
        set_field(&mut image, i, (0x1ba0 + 0x20 * slot as u32) as u16);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), live as *mut u8, image.len());
    }
    let cnt = session.expected_len();
    let add16: Vec<u8> = {
        let mut v = Vec::with_capacity(16);
        for f in [11.0f32, 22.0, 33.0, 44.0] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v
    };
    let all_done = |s: &BatchSession| -> bool {
        let slots = read_slots(s, cnt);
        slots.len() == 64 && slots.iter().all(|x| **x == add16[..])
    };

    // Iteration 1 (cold): submit + tight-polled ramp-done latency.
    session.zero_output(cnt).expect("zero");
    let cold_ns = session.submit().expect("submit");
    let t_done = Instant::now();
    let mut done_ns = u64::MAX;
    while t_done.elapsed().as_nanos() < 2_000_000_000 {
        if all_done(&session) {
            done_ns = t_done.elapsed().as_nanos() as u64;
            break;
        }
        std::thread::sleep(Duration::from_micros(10));
    }

    // Warm iterations: isolated steady-state submit cost — same shape
    // as native_batch_replay --iters (zero, submit TIMED, then wait
    // for completion so the queue never builds and backpressure does
    // not pollute the measurement).
    const ITERS: usize = 100;
    let mut sum = 0u128;
    let mut min_ns = u64::MAX;
    let mut fails = 0usize;
    for _ in 1..ITERS {
        session.zero_output(cnt).expect("zero");
        let ns = session.submit().expect("submit");
        sum += ns as u128;
        min_ns = min_ns.min(ns);
        let t = Instant::now();
        let mut ok1 = false;
        while t.elapsed() < Duration::from_secs(2) {
            if all_done(&session) {
                ok1 = true;
                break;
            }
            std::thread::sleep(Duration::from_micros(10));
        }
        if !ok1 {
            fails += 1;
        }
    }
    let avg = sum as f64 / (ITERS - 1) as f64;
    let ok = fails == 0;
    let statuses = {
        let recs = session.drain_notifications_verbose();
        recs.iter().map(|r| r.2).collect::<Vec<u64>>()
    };
    println!(
        "deep N={n:<4} (ramp 64 + hold {}): warm submit avg {:.2} us (min {:.2}) -> {:.4} us/dispatch | cold submit {:.1} us, ramp-done {:.1} us | bit-exact={ok} fails={fails} statuses={statuses:?}",
        n.saturating_sub(64),
        avg / 1e3,
        min_ns as f64 / 1e3,
        avg / n as f64 / 1e3,
        cold_ns as f64 / 1e3,
        if done_ns == u64::MAX { -1.0 } else { done_ns as f64 / 1e3 },
    );
}

fn main() {
    // --deep N mode: N blocks per trap0 (safe ramp+hold pattern).
    if let Some(pos) = std::env::args().position(|a| a == "--deep") {
        let n: usize = std::env::args()
            .nth(pos + 1)
            .and_then(|x| x.parse().ok())
            .unwrap_or(170);
        run_deep(n);
        return;
    }
    // --author N mode: dxdirect-authored stream (not a replay).
    if let Some(pos) = std::env::args().position(|a| a == "--author") {
        let n: usize = std::env::args()
            .nth(pos + 1)
            .and_then(|x| x.parse().ok())
            .unwrap_or(10);
        // A dxdirect-chosen ascending slot set (the proven-safe field
        // rule: non-decreasing, inside the captured range [0, 63]).
        let slots: Vec<usize> = (0..n)
            .map(|i| (i * 63 / n.saturating_sub(1).max(1)).min(63))
            .collect();
        println!("== dxdirect-AUTHORED stream: {n} dispatches ==");
        run_authored(&slots);
        return;
    }
    let only = std::env::args().nth(1);
    let run = |name: &str, f: Box<dyn Fn(&mut [u8])>| {
        if only.as_deref() == Some(name) || only.is_none() {
            run_experiment(name, f);
        }
    };
    println!("== batch authoring probes (fresh session each) ==");
    run("baseline", Box::new(|_img| {}));
    run("truncate", Box::new(|img| {
        for b in 1..NBLOCKS {
            let o = b * BLOCK;
            img[o..o + BLOCK].iter_mut().for_each(|x| *x = 0);
        }
    }));
    run("shift0", Box::new(|img| {
        set_field(img, 0, field(img, 1)); // block0 takes block1's value
    }));
    run("dup01", Box::new(|img| {
        for b in 0..4 {
            set_field(img, b, 0x1ba0);
        }
    }));
    run("skip1", Box::new(|img| {
        let o = 1 * BLOCK;
        img[o..o + BLOCK].iter_mut().for_each(|x| *x = 0);
    }));
    // REMOVED per the hardened protocol (NOTES "GPU WEDGE"): retarget
    // (decreasing fields) WEDGED the GPU system-wide for tens of minutes;
    // below/above63 (out-of-range fields), swap01 and decr1 are the same
    // class of risk. The conservative authoring rule (non-decreasing,
    // in-range fields) is sufficient — boundary-testing is NOT worth a
    // wedge. Do not re-add these.
}