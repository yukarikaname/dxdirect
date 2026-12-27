#![cfg(target_os = "macos")]
// The copy-kernel transplant: m6_copy.cap's real copy kernel body, patched
// into the LIVE add session, dispatched on hostile bit patterns.
//
// Background: the m6_add/m6_copy captures' shader libraries differ in
// exactly one kernel unit — the slot at 0x6c0, bodies diverging at 0x6d4:
//
//   add (30 B): 08 00 09 05 | 04 03 20 08 80 00 68 00 | e5 01 05 01 01 00
//               01 00 | 89 01 | 08 03 | 21 28 00 00 | 08 04
//   copy (14 B): 68 00 | a9 01 | 04 03 | 21 28 00 00 | 01 00 | 08 04
//
// (fadd opcode e5 at 0x6e0 proven by the single-byte mul patch; the copy
// body drops the b-load + arith and re-encodes the store 89->a9 — see
// NOTES "G18G kernel opcode family".) The unit header 0x6c0..0x6d3 and
// everything past 0x6f2 are IDENTICAL between the captures, so the patch
// is 14 body bytes + 16 zero bytes (erasing add's tail up to the old
// terminator) — no length field to fix, terminator 08 04 included.
//
// Dispatch rounds (one session, default bindings a=region+0, b=+0x100,
// out=+0x200):
//   1. CONTROL (add kernel, b forced 0): hostile a-pattern through the
//      add path — expect the caveat visible (-0.0 -> +0.0 at least).
//   2. TRANSPLANT (copy body patched): the SAME a-pattern must come back
//      BIT-EXACT at out — -0.0 keeps its sign, NaN keeps its payload,
//      the denormal survives.
//   3. RE-STAGE + TRANSPLANT again: the shader restore/re-patch cycle
//      works per dispatch.
//   4. CONTROL (add kernel, no patches): the session still adds — nothing
//      poisoned.
//
// Run: cargo run -p dxd-agx --example native_copy_kernel
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

/// Hostile 16-byte pattern: -0.0, quiet NaN with payload, denormal, 3.14159.
const HOSTILE: [u8; 16] = [
    0x00, 0x00, 0x00, 0x80, // -0.0   (add: +0.0 — sign lost)
    0xCD, 0xAB, 0xC0, 0x7F, // NaN    (add: canonicalized at best)
    0xAB, 0x2A, 0x00, 0x00, // denorm (add: + b may flush)
    0xDB, 0x0F, 0x49, 0x40, // 3.14159
];

/// m6_copy.cap's kernel body at library offset 0x6d4 (14 B), then 16 zero
/// bytes erasing the add tail (0x6e2..0x6f2) — byte-identical to the copy
/// capture's library in 0x6d4..0x6f2.
const COPY_BODY: [u8; 14] = [
    0x68, 0x00, 0xa9, 0x01, 0x04, 0x03, 0x21, 0x28, 0x00, 0x00, 0x01, 0x00, 0x08, 0x04,
];
const COPY_PATCH_BASE: usize = 0x6d4;
const COPY_ERASE_BASE: usize = 0x6e2;
const COPY_ERASE_LEN: usize = 16;

fn copy_patches() -> Vec<(usize, u8)> {
    let mut p = Vec::new();
    for (i, &b) in COPY_BODY.iter().enumerate() {
        p.push((COPY_PATCH_BASE + i, b));
    }
    for i in 0..COPY_ERASE_LEN {
        p.push((COPY_ERASE_BASE + i, 0u8));
    }
    p
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

const A_OFF: usize = 0x0;
const OUT_OFF: usize = 0x200;

/// Wait for the dispatch to complete: the kext posts two notification
/// entries per job; dispatch() drains the ring at its start, so waiting
/// for >=1 fresh entry plus a grace period means the job has run. (Reading
/// the out slot BEFORE this races the job — an earlier version of this
/// probe read zeros for every round.)
fn wait_done(session: &NativeSession, ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if !session.drain_notifications_verbose().is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(20));
}

/// Poll the out slot until it matches `want` (or the timeout expires and
/// the current content is returned for diagnosis).
fn poll_out(session: &NativeSession, want: &[u8], ms: u64) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if let Ok(slice) = session.region_read(OUT_OFF, 16) {
            if slice == want {
                return slice;
            }
        }
        if Instant::now() >= deadline {
            return session.region_read(OUT_OFF, 16).unwrap_or_default();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn hostile_f32(bytes: &[u8; 16]) -> [f32; 4] {
    [
        f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
    ]
}

fn notes(session: &NativeSession, tag: &str) {
    let ns = session.drain_notifications_verbose();
    for (i, (start, end, status)) in ns.iter().enumerate() {
        println!(
            "    {tag} note[{i}]: dur={}us status={status:#x}{}",
            (end.wrapping_sub(*start)) / 1000,
            if *status != 0 { "  <-- ERROR" } else { "" }
        );
    }
    if ns.is_empty() {
        println!("    {tag}: no notifications");
    }
}

/// Scan `cur` vs `base` and report every changed run (offset, len, first
/// 8 bytes of each) — the kernel's write map.
fn scan_diff(base: &[u8], cur: &[u8], tag: &str) {
    let mut runs = 0;
    let mut i = 0;
    while i < base.len().min(cur.len()) {
        if base[i] != cur[i] {
            let mut j = i;
            while j < cur.len() && base[j] != cur[j] {
                j += 1;
            }
            let head: Vec<String> = cur[i..(i + 8).min(j)].iter().map(|b| format!("{b:02x}")).collect();
            println!("    {tag} changed @{:#06x}..{:#06x} ({} B): {} ...", i, j, j - i, head.join(" "));
            runs += 1;
            i = j;
        } else {
            i += 1;
        }
    }
    if runs == 0 {
        println!("    {tag}: NO changes vs snapshot");
    }
    // Where did the hostile pattern land, if anywhere?
    let pat = [0x00, 0x00, 0x00, 0x80, 0xCD, 0xAB, 0xC0, 0x7F];
    let mut off = 0;
    while off + 8 <= cur.len() {
        if cur[off..off + 8] == pat {
            println!("    {tag}: hostile-pattern head at +{off:#x}");
        }
        off += 1;
    }
}

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    // Snapshot the region right after setup (the restored captured image)
    // — every kernel write shows up as a diff against it. Also snapshot
    // EVERY other restored memory image: if the transplanted kernel's
    // store targets a binding beyond the region's three slots (arg
    // buffers, shmem, streams, ...), the write shows up there instead.
    let snap = session.region_read(0, 0x20000).expect("region snapshot");
    let mut other_snaps: Vec<(u64, Vec<u8>)> = Vec::new();
    for &(cap, live, len) in session.mem_targets() {
        if live == 0 || len == 0 {
            continue;
        }
        let data = unsafe { std::slice::from_raw_parts(live as *const u8, len) }.to_vec();
        other_snaps.push((cap, data));
    }
    println!("snapshot: region + {} other images", other_snaps.len());

    // Round 1: CONTROL via own_a — add kernel, b = 0, hostile a. (The
    // backend stages with region_raw_writes at 0x1000; offset-0 raw writes
    // behaved differently in an earlier run — this round isolates the
    // staging path from the kernel question.)
    session
        .dispatch(&DispatchOptions {
            own_a: Some(hostile_f32(&HOSTILE)),
            region_b: Some([0.0; 4]),
            ..Default::default()
        })
        .expect("dispatch control");
    wait_done(&session, 1000);
    let ctrl = session.region_read(OUT_OFF, 16).unwrap_or_default();
    notes(&session, "r1");
    println!("round 1 CONTROL own_a (add, b=0): out = {}", hexs(&ctrl));
    println!(
        "           a     = {}   (-0.0 -> +0.0: {})",
        hexs(&HOSTILE),
        if ctrl[0..4] == [0x00, 0x00, 0x00, 0x00] { "yes" } else { "no?!" }
    );

    // Round 1b: same control via region_raw_writes (staging-path check).
    session
        .dispatch(&DispatchOptions {
            region_raw_writes: vec![(A_OFF, HOSTILE.to_vec())],
            region_b: Some([0.0; 4]),
            ..Default::default()
        })
        .expect("dispatch control raw");
    wait_done(&session, 1000);
    let ctrl_raw = session.region_read(OUT_OFF, 16).unwrap_or_default();
    notes(&session, "r1b");
    println!("round 1b CONTROL raw_writes:     out = {}  (matches r1: {})", hexs(&ctrl_raw), ctrl_raw == ctrl);

    // Round 2: TRANSPLANT — copy kernel body, same hostile a (own_a).
    // The copy program has TWO buffers (a=slot0, out=slot1); the add
    // session's slot 1 is `b` — the region-diff scan proved the transplanted
    // kernel stores its load into slot 1 (region+0x100). Redirect slot 1 to
    // the real out slot (+0x200) for the transplant rounds.
    let out_slot = (1u32, dxd_agx::native::NativeSession::REGION_RID + 0x200);
    session
        .dispatch(&DispatchOptions {
            own_a: Some(hostile_f32(&HOSTILE)),
            bind_slots: vec![out_slot],
            shader_patches: copy_patches(),
            ..Default::default()
        })
        .expect("dispatch transplant");
    let got = poll_out(&session, &HOSTILE, 1000);
    notes(&session, "r2");
    println!("round 2 TRANSPLANT (copy):       out = {}", hexs(&got));
    let exact = got == HOSTILE;
    println!("           a     = {}   bit-exact: {}", hexs(&HOSTILE), exact);
    let cur = session.region_read(0, 0x20000).unwrap_or_default();
    scan_diff(&snap, &cur, "r2");
    // Scan every other live image for kernel writes.
    for (i, (cap, base)) in other_snaps.iter().enumerate() {
        let len = base.len();
        let live = session.mem_targets()[i].1;
        let cur = unsafe { std::slice::from_raw_parts(live as *const u8, len) };
        let mut runs = 0;
        let mut off = 0;
        while off < len {
            if base[off] != cur[off] {
                let mut j = off;
                while j < len && base[j] != cur[j] {
                    j += 1;
                }
                let head: Vec<String> = cur[off..(off + 8).min(j)].iter().map(|b| format!("{b:02x}")).collect();
                println!("    r2 image {cap:#x} changed @{off:#x}..{j:#x} ({} B): {} ...", j - off, head.join(" "));
                runs += 1;
                off = j;
            } else {
                off += 1;
            }
        }
        if runs > 0 {
            println!("    r2 image {cap:#x}: {runs} changed runs");
        }
    }

    // Round 3: re-stage a different pattern, transplant again.
    let pat2: [u8; 16] = [
        0x00, 0x00, 0xC0, 0xFF, // -inf
        0x00, 0x00, 0xF0, 0x7F, // +inf
        0x01, 0x00, 0x00, 0x00, // smallest denormal
        0x00, 0x00, 0x00, 0x80, // -0.0 again
    ];
    session
        .dispatch(&DispatchOptions {
            own_a: Some(hostile_f32(&pat2)),
            bind_slots: vec![out_slot],
            shader_patches: copy_patches(),
            ..Default::default()
        })
        .expect("dispatch transplant 2");
    let got2 = poll_out(&session, &pat2, 1000);
    notes(&session, "r3");
    println!("round 3 TRANSPLANT #2:           out = {}  bit-exact: {}", hexs(&got2), got2 == pat2);

    // Round 4: CONTROL — add kernel restored (no patches), normal floats.
    session
        .dispatch(&DispatchOptions {
            own_a: Some([1.0, 2.0, 3.0, 4.0]),
            region_b: Some([10.0, 20.0, 30.0, 40.0]),
            ..Default::default()
        })
        .expect("dispatch control 2");
    let expect4 = [11.0f32, 22.0, 33.0, 44.0];
    let want4: Vec<u8> = expect4.iter().flat_map(|f| f.to_le_bytes()).collect();
    let got4 = poll_out(&session, &want4, 1000);
    notes(&session, "r4");
    println!("round 4 CONTROL (add again):     out = {}  sum-ok: {}", hexs(&got4), got4 == want4);
    let cur4 = session.region_read(0, 0x20000).unwrap_or_default();
    scan_diff(&snap, &cur4, "r4");

    // Round 5: the a3-format add kernel WITH the fill CDM bit set
    // (0x04 = 0x01000040). The bit is REQUIRED for the e1-format fill
    // unit (CDM_OFF discrimination: bit clear -> garbage). Is it
    // harmless for a3 (a general unit-valid flag) or format-specific
    // (a3's declaration lives at code+6, not the header)?
    session
        .dispatch(&DispatchOptions {
            own_a: Some([5.0, 5.0, 5.0, 5.0]),
            region_b: Some([1.0, 1.0, 1.0, 1.0]),
            cdm_patches: vec![(0x04, 0x0100_0040)],
            ..Default::default()
        })
        .expect("dispatch add with fill bit");
    wait_done(&session, 1000);
    let want5: Vec<u8> = [6.0f32; 4].iter().flat_map(|f| f.to_le_bytes()).collect();
    let got5 = poll_out(&session, &want5, 1000);
    notes(&session, "r5");
    println!(
        "round 5 ADD + fill CDM bit: out = {}  sum-ok: {}",
        hexs(&got5),
        got5 == want5
    );

    if exact && got2 == pat2 && got4 == want4 {
        println!(
            "\nRESULT: COPY KERNEL ALIVE — the transplanted m6_copy body runs\n\
             in the add session: hostile patterns come back BIT-EXACT and the\n\
             add kernel still works after. The GPU copy path can drop its\n\
             denormal/-0.0/NaN fallback caveat."
        );
    } else {
        println!(
            "\nRESULT: transplant not (yet) bit-exact. Rounds above show what\n\
             the patched body actually produced — decode from there."
        );
    }
}
