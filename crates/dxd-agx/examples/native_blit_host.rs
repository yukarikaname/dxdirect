#![cfg(target_os = "macos")]
//! Requires feature `agx-examples` AND `agx-research-captures` (the
//! latter only where the local Apple-proprietary capture exists — not
//! distributed; see THIRD_PARTY.md).
// The FIRST blit_uber_buf_to_buf hosting experiment.
//
// Placement (solved, 042bcab): blit's 770 B unit goes at library 0x680
// (its code at 0x6c0 — the same +0x40 slot skeleton as add/fill),
// overwriting the proven-DEAD variant region (0x740..0x982).
//
// Unknowns this probe attacks:
//   - the 69 05/8c 50 declaration's stream/CDM/geometry requirements;
//   - the binding layout (which slots blit reads/writes).
//
// Method: stage four distinct 4 KiB patterns (A=0xA5 @ +0, B=0x5A @
// +0x1000, C=0xC3 @ +0x2000, D=0x3C @ +0x3000) in region #2; patch the
// blit unit in; dispatch with the CDM e1 bit (0x01000040); scan EVERY
// restored image for pattern occurrences + changed runs after each
// round. Rounds:
//   R1: add stream (default), default threads (captured 4)
//   R2: add stream, 1024 threads
//   R3: fill stream #23 transplanted, 1024 threads
//
// Outcomes are all informative: a pattern MOVING = binding found;
// garbage writes = wrong stream/declaration resolution (decode from
// the bytes); no writes = job rejected (geometry/CDM).
//
// Run: cargo run -p dxd-agx --example native_blit_host
use dxd_agx::native::{DispatchOptions, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
use std::time::{Duration, Instant};

/// blit_uber_buf_to_buf's unit (770 B, e1 header first — refs/
/// g18g-metallib/blit_uber_buf_to_buf.bin).
const BLIT_UNIT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../backends/agx/refs/g18g-metallib/blit_uber_buf_to_buf.bin"
));
const BLIT_SLOT: usize = 0x680;

/// fill's stream #23 image (R3's alternative stream).
const FILL_STREAM23: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../backends/agx/refs/m6_fill_stream23.bin"
));
const STREAM23_CAPTURED: u64 = 0x10b608000;

const PAT_A: u8 = 0xA5;
const PAT_B: u8 = 0x5A;
const PAT_C: u8 = 0xC3;
const PAT_D: u8 = 0x3C;
const PAT_LEN: usize = 4096;

fn unit_patches() -> Vec<(usize, u8)> {
    BLIT_UNIT
        .iter()
        .enumerate()
        .map(|(i, &b)| (BLIT_SLOT + i, b))
        .collect()
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

/// Where does byte `pat` occur in `data`? Report run heads.
fn pattern_sites(data: &[u8], pat: u8, tag: &str) {
    let mut i = 0;
    while i < data.len() {
        if data[i] == pat {
            let mut j = i;
            while j < data.len() && data[j] == pat {
                j += 1;
            }
            if j - i >= 16 {
                println!("    {tag}: pattern {pat:#02x} run @{:#x}..{:#x} ({} B)", i, j, j - i);
            }
            i = j;
        } else {
            i += 1;
        }
    }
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
    std::thread::sleep(Duration::from_millis(30));
    let notes = session.drain_notifications_verbose();
    for (i, (_, _, status)) in notes.iter().enumerate() {
        if *status != 0 {
            println!("    note[{i}]: status={status:#x}  <-- ERROR");
        }
    }
}

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");
    println!(
        "blit unit: {} B -> library slot {:#x}",
        BLIT_UNIT.len(),
        BLIT_SLOT
    );

    // Baseline = the captured region image (post-setup, no dispatch).
    // Region #2 is RESET by every dispatch, so the patterns must ride
    // region_raw_writes (applied after the reset) — pre-staging would be
    // wiped before the job runs.
    let base = session.region_read(0, 0x20000).expect("region read");
    let staging = vec![
        (0usize, vec![PAT_A; PAT_LEN]),
        (0x1000, vec![PAT_B; PAT_LEN]),
        (0x2000, vec![PAT_C; PAT_LEN]),
        (0x3000, vec![PAT_D; PAT_LEN]),
    ];

    let run_round = |session: &mut NativeSession, tag: &str, threads: Option<u32>| {
        // Per-round baselines of EVERY restored image (region + others):
        // kext bookkeeping noise stays bounded to one round.
        let mut img_base: Vec<(u64, Vec<u8>)> = Vec::new();
        for &(cap, live, len) in session.mem_targets() {
            if live == 0 || len == 0 {
                continue;
            }
            let data =
                unsafe { std::slice::from_raw_parts(live as *const u8, len) }.to_vec();
            img_base.push((cap, data));
        }

        let mut opts = DispatchOptions {
            region_raw_writes: staging.clone(),
            shader_patches: unit_patches(),
            cdm_patches: vec![(0x04, 0x0100_0040)],
            ..Default::default()
        };
        if let Some(t) = threads {
            opts.cdm_patches.push((0x10, t));
        }
        session.dispatch(&opts).expect("dispatch");
        wait_done(session, 1500);

        // Diff every image; report changed runs + pattern occurrences
        // (the four staged patterns are known — anything else is blit
        // moving data).
        for (idx, &(cap, ref b0)) in img_base.iter().enumerate() {
            let len = b0.len();
            let live = session.mem_targets()[idx].1;
            let cur = unsafe { std::slice::from_raw_parts(live as *const u8, len) };
            let mut runs = 0;
            let mut i = 0;
            while i < len {
                if b0[i] != cur[i] {
                    let mut j = i;
                    while j < len && b0[j] != cur[j] {
                        j += 1;
                    }
                    // Skip the known staging area in the region image.
                    let is_staging = cap == NATIVE_CALLS[2].cap8
                        && i < 0x4000
                        && (cur[i] == PAT_A
                            || cur[i] == PAT_B
                            || cur[i] == PAT_C
                            || cur[i] == PAT_D);
                    if !is_staging {
                        println!(
                            "    {tag} img {cap:#x}: changed @{:#x}..{:#x} ({} B): {} ...",
                            i,
                            j,
                            j - i,
                            hexs(&cur[i..(i + 8).min(j)])
                        );
                    }
                    runs += 1;
                    i = j;
                } else {
                    i += 1;
                }
            }
            if runs == 0 && cap == NATIVE_CALLS[2].cap8 {
                println!("    {tag}: region — only the staged patterns changed");
            }
            // Pattern occurrences outside staging.
            for pat in [PAT_A, PAT_B, PAT_C, PAT_D] {
                let mut off = 0;
                while off + 16 <= len {
                    if cur[off..off + 16] == [pat; 16] {
                        let in_staging = cap == NATIVE_CALLS[2].cap8
                            && ((off < 0x1000 && pat == PAT_A)
                                || (0x1000..0x2000).contains(&off) && pat == PAT_B
                                || (0x2000..0x3000).contains(&off) && pat == PAT_C
                                || (0x3000..0x4000).contains(&off) && pat == PAT_D);
                        if !in_staging {
                            println!(
                                "    {tag} img {cap:#x}: PATTERN {pat:#02x} at +{off:#x}"
                            );
                        }
                        off += 16;
                        continue;
                    }
                    off += 1;
                }
            }
        }
    };

    println!("\nR1: add stream, default threads (4):");
    run_round(&mut session, "R1", None);

    println!("\nR2: add stream, 1024 threads:");
    run_round(&mut session, "R2", Some(1024));

    // R3: transplant fill's stream #23 (save add's image first for
    // potential restoration).
    let mut add_stream = Vec::new();
    for &(cap, live, len) in session.mem_targets() {
        if cap == STREAM23_CAPTURED && len >= FILL_STREAM23.len() {
            add_stream = unsafe {
                std::slice::from_raw_parts(live as *const u8, FILL_STREAM23.len()).to_vec()
            };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    FILL_STREAM23.as_ptr(),
                    live as *mut u8,
                    FILL_STREAM23.len(),
                );
            }
            println!("\nR3: fill stream #23 transplanted (add image saved: {} B)", add_stream.len());
        }
    }
    if add_stream.is_empty() {
        println!("stream #23 not found — R3 skipped");
    } else {
        run_round(&mut session, "R3", Some(1024));
    }

    println!(
        "\nDONE — interpret: pattern MOVES = bindings found; garbage =\n\
         wrong stream/decl resolution; NO changes = job rejected."
    );
}
