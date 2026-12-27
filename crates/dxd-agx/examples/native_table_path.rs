#![cfg(target_os = "macos")]
// The decisive "table lookup path" experiment.
//
// Question: does the kext find the binding table through the REFERENCES in
// the restored content (shmem#2's five u64 handles {0x100<<32|table_rid+off}
// at 0x10b5fc000+0x1cc..+0x1fc, and stream#23's raw u32 table_rid+0x1ba0 at
// 0x10b608000+0x2), or through internal per-connection state that the
// references merely mirror?
//
// Method (NORMAL session — no insertion, table stays at its captured rid):
//   1. copy the table's full 0xc000 image into region20 (rid 0x58000 —
//      proven resolvable for kernel bindings);
//   2. relink all six references from the table rid to region20's rid;
//   3. baseline dispatch (no redirects): a={1,2,3,4}, b={10,20,30,40},
//      expect out={11,22,33,44}.
//
// Outcomes:
//   {11,22,33,44} -> REFERENCES ARE LIVE: the kext resolves the table
//                    through content references. The insertion path can be
//                    revived by relinking to an inserted region + authoring
//                    the table entries there.
//   {0,0,0,0}     -> REFERENCES ARE DECORATIVE: the kext uses internal
//                    state; content relinking can never move the table.
//                    The only remaining path to fresh-resource bindability
//                    is kext-internal knowledge (disassembly).
//
// Run: cargo run -p dxd-agx --example native_table_path
use dxd_agx::native::{DispatchOptions, NativeSession};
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

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    // The table: captured rid, live rid, live VA.
    let table_cap_rid = (NATIVE_CALLS[33].cap0 & 0xFFFF_FFFF) as u32;
    let table_live_rid = session.live_rid(33);
    let table_va = session.live_va(NATIVE_CALLS[33].cap8);
    let r20 = session.region20_rid();
    println!(
        "table: cap rid={table_cap_rid:#x} live rid={table_live_rid:#x} va={table_va:#x} | region20: rid={r20:#x}"
    );
    if table_live_rid == 0 || table_va == 0 || r20 == 0 {
        println!("missing identifiers — abort");
        return;
    }

    // 1. Copy the table image (0xc000) into region20+0.
    let table_size: usize = 0xc000;
    let mut image = vec![0u8; table_size];
    // SAFETY: table_va is the kext mapping of the table resource.
    unsafe {
        std::ptr::copy_nonoverlapping(table_va as *const u8, image.as_mut_ptr(), table_size);
    }
    session
        .region20_write(0, &image)
        .expect("region20 write");
    // Verify the copy landed (entries at +0x1ba0).
    let check = session.region20_read(0x1ba0, 24).unwrap_or_default();
    println!("region20+0x1ba0 copied entries: {} (expect three handle u64s)", {
        let mut s = String::new();
        for c in check.chunks_exact(8) {
            let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            s.push_str(&format!("{v:#x} "));
        }
        s
    });

    // 2. Relink the six references: table rid -> region20 rid (same offsets).
    let handle_hi: u64 = 0x100u64 << 32;
    let entry_ref = table_live_rid.wrapping_add(0x1ba0);
    let mut hits = 0usize;
    for &(cap, live, len) in session.mem_targets() {
        let mut off = 0;
        while off + 8 <= len {
            // SAFETY: live mapping, off+8 <= len.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u64) };
            if v & 0xFFFF_FFFF_0000_0000 == handle_hi {
                let rid = (v & 0xFFFF_FFFF) as u32;
                if rid >= table_live_rid && rid < table_live_rid.wrapping_add(0xc000) {
                    let newv = handle_hi | u64::from(r20 + (rid - table_live_rid));
                    // SAFETY: same mapping.
                    unsafe {
                        std::ptr::write_unaligned((live + off as u64) as *mut u64, newv);
                    }
                    println!("  relink handle image {cap:#x} +{off:#x}: {v:#x} -> {newv:#x}");
                    hits += 1;
                }
            }
            off += 1;
        }
        let mut off = 0;
        while off + 4 <= len {
            // SAFETY: same mapping.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u32) };
            if v == entry_ref {
                let newv = r20.wrapping_add(0x1ba0);
                // SAFETY: same mapping.
                unsafe {
                    std::ptr::write_unaligned((live + off as u64) as *mut u32, newv);
                }
                println!("  relink raw image {cap:#x} +{off:#x}: {v:#x} -> {newv:#x}");
                hits += 1;
            }
            off += 1;
        }
    }
    println!("relink hits: {hits} (expect 6)");

    // 3. Baseline dispatch — the kernel must read a/b/out through the
    //    relinked table (now living in region20).
    session
        .dispatch(&DispatchOptions::default())
        .expect("dispatch");
    let expected = f32_bytes(&[11.0, 22.0, 33.0, 44.0]);
    match session.poll_output(&expected, Duration::from_secs(5)) {
        Ok(true) => println!(
            "\nRESULT: REFERENCES ARE LIVE — the kext resolved the table \
             through the relinked content references. The insertion path can \
             be revived (relink to an inserted region + author entries there)."
        ),
        Ok(false) => {
            let actual = session.read_output(16).unwrap_or_default();
            println!("\nRESULT: REFERENCES ARE DECORATIVE — GPU output {:?}", floats(&actual));
            println!("  The kext uses internal state for table lookup; content");
            println!("  relinking can never move it. Fresh-resource bindability");
            println!("  requires kext-internal knowledge (disassembly).");
        }
        Err(e) => println!("\npoll error: {e}"),
    }
}