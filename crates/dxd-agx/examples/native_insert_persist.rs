#![cfg(target_os = "macos")]
// Multi-dispatch persistence test for the inserted region.
//
// native_insert_unlock proved ONE dispatch binds a/b/out through a
// self-authored table inside a step-32 inserted region. The backend copy
// path, however, runs MANY dispatches per copy. Dispatch restores only
// touch shader_live / cdm_live / bind_live (the DISPLACED table at the
// shifted rid — references never reach it) / region_live (region #2) —
// nothing CPU-side touches the inserted region. But the kext might reset
// registered resources on its own (region #2's reset is CPU-side, yet the
// kext's own bookkeeping is unknown).
//
// This probe (the unlock recipe, then TWO dispatches):
//   dispatch #1: a={7} b={10,20,30,40} -> expect out={17,27,37,47}
//   re-stage:    a={9,9,9,9}, entries/markers re-checked
//   dispatch #2: -> expect out={19,29,39,49}
// Checks after EACH dispatch:
//   - the self-referential entries at ins.va+0x1ba0 survived;
//   - a marker float at ins.va+0x1c000 (data area, past the 48 KiB table
//     image) survived;
//   - the out slot holds the fresh sum.
//
// VERDICT: both dispatches correct + marker/entries intact -> the inserted
// region is a PERSISTENT bindable scratch: the backend can use it as a
// third copy window (W2) with per-dispatch CPU entry writes.
//
// Run: cargo run -p dxd-agx --example native_insert_persist
use dxd_agx::native::{DispatchOptions, InsertRegion, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
use std::time::Duration;

fn f32_bytes(vals: &[f32; 4]) -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    for f in vals {
        v.extend_from_slice(&f.to_le_bytes());
    }
    v
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

const A_OFF: usize = 0x1000;
const B_OFF: usize = 0x2000;
const OUT_OFF: usize = 0x3000;
const MARKER_OFF: usize = 0x1c000; // data area, past the table image

fn main() {
    let insertions = [InsertRegion {
        after_step: 32,
        clone_call: 2,
        patches: Vec::new(),
    }];
    let mut session =
        NativeSession::setup_with_insertions(false, &[], &insertions)
            .expect("setup with step-32 insertion");
    let ins = session
        .inserted_regions()
        .first()
        .expect("insertion fired")
        .clone();
    println!(
        "inserted region: rid={:#x} va={:#x} size={:#x}",
        ins.rid, ins.va, ins.size
    );

    // Unlock recipe: table image + self-referential entries + relink.
    let table_va = session.live_va(NATIVE_CALLS[33].cap8);
    let mut image = vec![0u8; 0xc000];
    // SAFETY: table_va is the kext mapping of the table resource.
    unsafe {
        std::ptr::copy_nonoverlapping(table_va as *const u8, image.as_mut_ptr(), 0xc000);
    }
    let handle_hi: u64 = 0x100u64 << 32;
    for (i, off) in [A_OFF, B_OFF, OUT_OFF].iter().enumerate() {
        let v = handle_hi | u64::from(ins.rid + *off as u32);
        image[0x1ba0 + i * 8..][..8].copy_from_slice(&v.to_le_bytes());
    }
    // SAFETY: ins.va is the kext mapping of the inserted region.
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), ins.va as *mut u8, 0xc000);
    }

    // Stage a / b / out-sentinel / marker.
    // SAFETY: same mapping.
    unsafe {
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[7.0, 7.0, 7.0, 7.0]).as_ptr(),
            (ins.va + A_OFF as u64) as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[10.0, 20.0, 30.0, 40.0]).as_ptr(),
            (ins.va + B_OFF as u64) as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[999.0; 4]).as_ptr(),
            (ins.va + OUT_OFF as u64) as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[4242.0; 4]).as_ptr(),
            (ins.va + MARKER_OFF as u64) as *mut u8,
            16,
        );
    }

    // Relink the six references to the inserted region's rid.
    let table_cap_rid = (NATIVE_CALLS[33].cap0 & 0xFFFF_FFFF) as u32;
    let entry_ref = table_cap_rid.wrapping_add(0x1ba0);
    let mut hits = 0usize;
    for &(_cap, live, len) in session.mem_targets() {
        let mut off = 0;
        while off + 8 <= len {
            // SAFETY: live mapping, off+8 <= len.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u64) };
            if v & 0xFFFF_FFFF_0000_0000 == handle_hi {
                let rid = (v & 0xFFFF_FFFF) as u32;
                if rid >= table_cap_rid && rid < table_cap_rid.wrapping_add(0xc000) {
                    let newv = handle_hi | u64::from(ins.rid + (rid - table_cap_rid));
                    // SAFETY: same mapping.
                    unsafe {
                        std::ptr::write_unaligned((live + off as u64) as *mut u64, newv);
                    }
                    hits += 1;
                }
            }
            off += 1;
        }
        let mut off = 0;
        while off + 4 <= len {
            // SAFETY: same mapping; off+4 <= len.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u32) };
            if v == entry_ref {
                let newv = ins.rid.wrapping_add(0x1ba0);
                // SAFETY: same mapping.
                unsafe {
                    std::ptr::write_unaligned((live + off as u64) as *mut u32, newv);
                }
                hits += 1;
            }
            off += 1;
        }
    }
    println!("relink hits: {hits} (expect 6)");

    // Check helper: entries + marker readback.
    let check_intact = |tag: &str| {
        let mut entries_ok = true;
        for (i, off) in [A_OFF, B_OFF, OUT_OFF].iter().enumerate() {
            let want = handle_hi | u64::from(ins.rid + *off as u32);
            // SAFETY: ins.va mapping.
            let got = unsafe {
                std::ptr::read_unaligned((ins.va + 0x1ba0 + (i as u64) * 8) as *const u64)
            };
            if got != want {
                entries_ok = false;
                println!("  {tag}: entry[{i}] CLOBBERED {got:#x} != {want:#x}");
            }
        }
        let mut marker = vec![0u8; 16];
        // SAFETY: ins.va mapping.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (ins.va + MARKER_OFF as u64) as *const u8,
                marker.as_mut_ptr(),
                16,
            );
        }
        let marker_ok = floats(&marker) == vec![4242.0; 4];
        if !marker_ok {
            println!("  {tag}: marker CLOBBERED {:?}", floats(&marker));
        }
        entries_ok && marker_ok
    };

    let mut all_ok = check_intact("pre-dispatch");

    for round in 0..2 {
        let (a, expect) = if round == 0 {
            ([7.0; 4], [17.0, 27.0, 37.0, 47.0])
        } else {
            // Re-stage a for round 2.
            // SAFETY: ins.va mapping.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    f32_bytes(&[9.0, 9.0, 9.0, 9.0]).as_ptr(),
                    (ins.va + A_OFF as u64) as *mut u8,
                    16,
                );
            }
            ([9.0; 4], [19.0, 29.0, 39.0, 49.0])
        };
        let _ = a;
        session
            .dispatch(&DispatchOptions::default())
            .expect("dispatch");
        std::thread::sleep(Duration::from_millis(300));

        let mut spot = vec![0u8; 16];
        // SAFETY: ins.va mapping.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (ins.va + OUT_OFF as u64) as *const u8,
                spot.as_mut_ptr(),
                16,
            );
        }
        let got = floats(&spot);
        let want = expect.map(|v| v).to_vec();
        let out_ok = got == want;
        println!(
            "dispatch #{}: out = {:?} (expect {:?}) {}",
            round + 1,
            got,
            want,
            if out_ok { "OK" } else { "MISMATCH" }
        );
        let intact = check_intact(&format!("post-dispatch-{}", round + 1));
        all_ok &= out_ok && intact;
    }

    if all_ok {
        println!(
            "\nRESULT: PERSISTENT — the inserted region + authored table \
             survive repeated dispatches; two consecutive self-authored \
             bindings produced fresh sums. The backend can use it as a \
             third copy window with per-dispatch CPU entry writes."
        );
    } else {
        println!("\nRESULT: NOT PERSISTENT — something resets/clobbers the \
                 inserted region across dispatches. Backend integration \
                 would need per-dispatch re-authoring (table image copy + \
                 relink) or a different placement.");
    }
}
