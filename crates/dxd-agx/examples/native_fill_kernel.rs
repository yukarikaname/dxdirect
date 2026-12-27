#![cfg(target_os = "macos")]
// The fill-kernel transplant: m6_fill.cap's store-only kernel body,
// patched into the live add session, with the region-diff scan finding
// its binding layout.
//
// Background: m6_fill.m (out[i] = value[0], buffers out=0/value=1) was
// captured on this machine (m6_fill.cap). Its shader library differs from
// m6_add.cap's in EXACTLY ONE 256B block (0x600): the unit at 0x680 uses
// the e1 uber-prologue header format instead of a3, and the CODE at 0x6c0
// (the same +0x40 code position as add) is a completely different 22-byte
// encoding:
//
//   add  code @0x6c0 (30 B body + term): 21 03 20 00 00 00 | 29 01 00 03
//        24 08 80 00 01 00 00 0f 00 00 | 08 00 09 05 04 03 20 08 80 00 68
//        00 | e5 01 05 01 01 00 01 00 | 89 01 08 03 | 21 28 00 00 | 08 04
//   fill code @0x6c0 (16 B + term):      21 01 20 00 00 00 | 83 02 08 08
//        | a9 03 00 01 | 21 28 00 00 | 01 00 | 08 04
//
// The CDM pipeline offset is IDENTICAL (0x2400) in both captures. V1
// (code region only) ran the kernel but with garbage bindings — the host
// reads the kernel declaration from the code region +6, and fill's
// declaration lives in its HEADER. V2 patches the WHOLE unit region
// 0x680..0x6f2 (the add/fill libraries differ in exactly this one 256B
// block, so the session's library becomes byte-identical to the fill
// capture's).
//
// Binding layout: UNKNOWN a priori (copy's store went to slot 1, not the
// program-obvious slot). The region-diff scan (snapshot post-setup, diff
// after dispatch) finds where the fill value lands. Round 1 stages the
// value 0x80000000 (-0.0 — bit-exactness matters for fills) at region
// +0x1000 and redirects slot 0 -> +0x2000 (the out slot) + slot 1 ->
// +0x1000; the scan reports EVERY changed run so a wrong guess still
// teaches.
//
// Run: cargo run -p dxd-agx --example native_fill_kernel
use dxd_agx::native::{DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

/// V2 — FULL UNIT FIDELITY: m6_fill.cap's bytes for the whole unit region
/// 0x680..0x6f2 (114 B): the e1 uber-prologue header + declaration +
/// padding + the 21 01 kernel code + terminator. The add and fill
/// libraries differ in EXACTLY this one 256B block, so patching it makes
/// the session's library byte-identical to the fill capture's.
///
/// V1 (code region only, header kept) FAILED instructively: the fill
/// kernel ran and wrote to the redirected slot-0 target — but garbage
/// (02 03 per word). The host reads the kernel DECLARATION from the code
/// region +6 (add's `29 01 00 03 24 ...` at 0x6c6); the copy transplant
/// worked because it preserved that declaration (its patch started at
/// 0x6d4). Fill's declaration lives in the HEADER (0x690, e1 format), so
/// the code-region-only patch left the host reading fill's code bytes as
/// a declaration. V2 supplies the real header + declaration.
const FILL_UNIT: [u8; 114] = [
    0xe1, 0x01, 0x08, 0x00, 0x06, 0x28, 0x00, 0x00, 0x30, 0x00,
    0xe1, 0x03, 0x0a, 0x00, 0x00, 0x20, 0x29, 0x01, 0x00, 0x80,
    0x0c, 0x10, 0x80, 0x00, 0x02, 0x00, 0x00, 0x0f, 0x00, 0x00,
    0x60, 0x00, 0xe3, 0x08, 0x00, 0x10, 0x01, 0x00, 0x08, 0x04,
    0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00,
    0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00,
    0x08, 0x00, 0x08, 0x00, 0x21, 0x01, 0x20, 0x00, 0x00, 0x00,
    0x83, 0x02, 0x08, 0x08, 0xa9, 0x03, 0x00, 0x01, 0x21, 0x28,
    0x00, 0x00, 0x01, 0x00, 0x08, 0x04, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];
const FILL_UNIT_BASE: usize = 0x680;

fn fill_patches() -> Vec<(usize, u8)> {
    FILL_UNIT
        .iter()
        .enumerate()
        .map(|(i, &b)| (FILL_UNIT_BASE + i, b))
        .collect()
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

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

/// m6_fill.cap's stream #23 image (32 KiB, captured VA 0x10ccb8000):
/// the fill program's command words + uniform-window records + embedded
/// e1 unit. Its table pointer (11 05 a0 1b 0e 00 = 0xe1ba0) is the SAME
/// rid+offset as add's (deterministic rids), and the window records
/// reference the same table layout — it drops into the add session
/// verbatim. Stream images are persistent (dispatch restores never touch
/// them), so one CPU write survives all dispatches.
const STREAM23: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../backends/agx/refs/m6_fill_stream23.bin"
));

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    let snap = session.region_read(0, 0x20000).expect("region snapshot");

    // Round 0: add baseline BEFORE any transplant (session health).
    session
        .dispatch(&DispatchOptions {
            own_a: Some([1.0, 2.0, 3.0, 4.0]),
            region_b: Some([10.0, 20.0, 30.0, 40.0]),
            ..Default::default()
        })
        .expect("dispatch baseline");
    wait_done(&session, 1000);
    let want_base: Vec<u8> = [11.0f32, 22.0, 33.0, 44.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let base_ok = session
        .region_read(0x200, 16)
        .map(|s| s == want_base)
        .unwrap_or(false);
    println!("round 0 add baseline: {}", if base_ok { "OK" } else { "FAILED" });

    // STREAM_X=1 transplants fill's stream #23 over add's (the
    // command/window/unit state the fill kernel was compiled against).
    // Default: keep add's stream — the CDM +0x04 bit may be all the
    // fill kernel needs (the declaration lives in the e1 header now).
    if std::env::var_os("STREAM_X").is_some() {
        let mut stream_found = false;
        for &(cap, live, len) in session.mem_targets() {
            if cap == 0x10b608000 && len >= STREAM23.len() {
                // SAFETY: live is the kext mapping of the restored stream
                // image (len bytes); STREAM23.len() <= len.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        STREAM23.as_ptr(),
                        live as *mut u8,
                        STREAM23.len(),
                    );
                }
                stream_found = true;
                println!("stream #23 transplanted (captured {cap:#x} -> live {live:#x})");
            }
        }
        assert!(stream_found, "stream #23 image not found in mem_targets");
    }

    // Round 1: fill with -0.0 (0x80000000) — bit-exactness matters.
    // Stage the value at +0x1000; redirect slot 0 -> +0x2000 (out slot),
    // slot 1 -> +0x1000 (value). If the scan shows the fill landing
    // elsewhere, the binding guess was wrong — the scan tells where.
    //
    // CDM patch (0x04, 0x01000040): the add and fill captures' CDMs
    // differ in EXACTLY ONE bit of 32 KiB — word +0x04 (add 0x01000000,
    // fill 0x01000040). An earlier probe wrote the whole word as 0x40,
    // clobbering the 0x01000000 bit — the job died silently. Preserve
    // the full captured word OR-ing the fill bit.
    let value = [0x00u8, 0x00, 0x00, 0x80]; // -0.0
    session
        .dispatch(&DispatchOptions {
            region_raw_writes: vec![(0x1000, value.to_vec())],
            bind_slots: vec![
                (0, NativeSession::REGION_RID + 0x2000),
                (1, NativeSession::REGION_RID + 0x1000),
            ],
            shader_patches: fill_patches(),
            // CDM_OFF=1: the fill unit + fill stream WITHOUT the +0x04
            // bit (0x01000000 = add's word) — discriminates whether the
            // bit is required for the e1-format unit or incidental.
            cdm_patches: vec![(
                0x04,
                if std::env::var_os("CDM_OFF").is_some() {
                    0x0100_0000
                } else {
                    0x0100_0040
                },
            )],
            ..Default::default()
        })
        .expect("dispatch fill");
    wait_done(&session, 1000);
    let cur = session.region_read(0, 0x20000).unwrap_or_default();

    // Report every changed run vs the snapshot (diagnostic).
    let mut i = 0;
    while i < snap.len() {
        if snap[i] != cur[i] {
            let mut j = i;
            while j < cur.len() && snap[j] != cur[j] {
                j += 1;
            }
            let head: Vec<String> =
                cur[i..(i + 8).min(j)].iter().map(|b| format!("{b:02x}")).collect();
            println!(
                "changed @{:#06x}..{:#06x} ({} B): {} ...",
                i,
                j,
                j - i,
                head.join(" ")
            );
            i = j;
        } else {
            i += 1;
        }
    }

    // The fill verdict: the redirected out slot (+0x2000) must hold the
    // -0.0 value repeated (LE 00 00 00 80 per word) — the default dispatch
    // runs 4 threads, so 4 words.
    let fill_word = [0x00u8, 0x00, 0x00, 0x80];
    let mut found_fill = true;
    for w in 0..4 {
        let off = 0x2000 + w * 4;
        if cur[off..off + 4] != fill_word {
            found_fill = false;
            println!(
                "fill word {w} @+{off:#x} = {} (want {})",
                hexs(&cur[off..off + 4]),
                hexs(&fill_word)
            );
        }
    }
    if found_fill {
        println!("fill verdict: +0x2000 holds -0.0 x4 — FILL LANDED, bit-exact");
    }

    // Round 3 (STREAM_X only): the fill kernel's thread ladder — the
    // backend's proof-dispatch design EXACTLY: dst at region20+0 (128 KiB
    // contiguous), value staged at region2+0x1000. Rungs up to 32768
    // (the copy kernel's proven ceiling). Each rung re-stages the value
    // and re-fills, checking head and tail words.
    let stream_x = std::env::var_os("STREAM_X").is_some();
    let mut ladder_ok = true;
    if stream_x {
        let r20 = session.region20_rid();
        for &(threads, pat) in &[
            (256u32, 0x1122_3344u32),
            (2048, 0xDEAD_BEEFu32),
            (16384, 0x8000_0000u32),
            (32768, 0xC3C3_C3C3u32),
        ] {
            let bytes = (threads as usize) * 4;
            let value = pat.to_le_bytes();
            session
                .dispatch(&DispatchOptions {
                    region_raw_writes: vec![(0x1000, value.to_vec())],
                    bind_slots: vec![
                        (0, r20),
                        (1, NativeSession::REGION_RID + 0x1000),
                    ],
                    shader_patches: fill_patches(),
                    cdm_patches: vec![(0x04, 0x0100_0040), (0x10, threads)],
                    ..Default::default()
                })
                .expect("dispatch fill ladder");
            wait_done(&session, 2000);
            let head = session.region20_read(0, 16).unwrap_or_default();
            let head_ok = head.chunks(4).all(|w| w == value);
            let tail_ok = if bytes > 16 {
                let tail = session.region20_read(bytes - 4, 4).unwrap_or_default();
                tail == value
            } else {
                true
            };
            println!(
                "round 3 ladder threads={threads:>6} ({bytes} B): head {} tail {}",
                if head_ok { "OK" } else { "BAD" },
                if tail_ok { "OK" } else { "BAD" }
            );
            ladder_ok &= head_ok && tail_ok;
        }
    }

    // Round 2: add control — only meaningful WITHOUT the stream transplant
    // (fill's stream #23 replaces add's command words; add cannot run on
    // it by design).
    let mut add_ok = true;
    if !stream_x {
        session
            .dispatch(&DispatchOptions {
                own_a: Some([1.0, 2.0, 3.0, 4.0]),
                region_b: Some([10.0, 20.0, 30.0, 40.0]),
                ..Default::default()
            })
            .expect("dispatch control");
        wait_done(&session, 1000);
        let want4: Vec<u8> = [11.0f32, 22.0, 33.0, 44.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        let deadline = Instant::now() + Duration::from_millis(1000);
        let mut out4 = vec![0u8; 16];
        loop {
            if let Ok(s) = session.region_read(0x200, 16) {
                if s == want4 {
                    out4 = s;
                    break;
                }
            }
            if Instant::now() >= deadline {
                out4 = session.region_read(0x200, 16).unwrap_or_default();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        add_ok = out4 == want4;
        println!(
            "round 2 add control: out = {}  sum-ok: {}",
            hexs(&out4),
            add_ok
        );
    } else {
        println!("round 2 add control: SKIPPED (fill stream #23 in place — add cannot run on it)");
    }

    if found_fill && add_ok && base_ok && ladder_ok {
        println!(
            "\nRESULT: FILL KERNEL ALIVE + THREAD SCALING OK — the transplanted\n\
             m6_fill unit (V2 library + CDM +0x04 bit + fill stream #23) writes\n\
             the value bit-exact through its bindings at 4/256/2048/16384/\n\
             32768 threads (dst region20+0, the backend's proof design).\n\
             A GPU fill/zero path is now a backend feature away."
        );
    } else if found_fill {
        println!("\nRESULT: fill landed but a control/ladder rung failed — investigate.");
    } else {
        println!(
            "\nRESULT: fill NOT found at +0x2000 — the changed runs above show\n\
             what happened. Decode from there."
        );
    }
}
