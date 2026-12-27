#![cfg(target_os = "macos")]
// The FULL UNLOCK test: a fresh, self-authored, bindable 128 KiB GPU region.
//
// Established by native_table_path + native_insert_pretable (SELF_TABLE):
//   - the kext resolves the binding table through the CONTENT REFERENCES
//     (shmem#2 handles + stream#23 raw entry pointer);
//   - a region inserted at step 32 (before the table-creation call [33])
//     gets a RESOLVABLE rid; the shifted table's rid (0x108000) is NOT.
//
// This probe combines them:
//   1. insert a region clone at step 32 (fresh 128 KiB storage);
//   2. copy the table image into it and REWRITE the three entries at
//      +0x1ba0 to point at the inserted region itself (self-referential:
//      a -> rid+0x1000, b -> rid+0x2000, out -> rid+0x3000);
//   3. stage a={7,7,7,7}, b={10,20,30,40}, out-sentinel={999,999,999,999};
//   4. relink the six references to the inserted region's rid;
//   5. baseline dispatch (no redirects).
//
// Read ins.va+0x3000 after the dispatch:
//   {17,27,37,47} -> FULL UNLOCK: the kernel read a/b and wrote out through
//                    bindings resolved to the fresh inserted region. dxdirect
//                    owns a bindable GPU region end to end.
//   {999,...}     -> sentinel intact: entries not used (kernel wrote nowhere)
//   {0,0,0,0}     -> kernel ran, wrote zeros (entries resolved to nothing)
//
// Run: cargo run -p dxd-agx --example native_insert_unlock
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

// Offsets inside the inserted region.
const A_OFF: usize = 0x1000;
const B_OFF: usize = 0x2000;
const OUT_OFF: usize = 0x3000;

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

    // 1. Copy the table image into the inserted region.
    let table_va = session.live_va(NATIVE_CALLS[33].cap8);
    let mut image = vec![0u8; 0xc000];
    // SAFETY: table_va is the kext mapping of the table resource.
    unsafe {
        std::ptr::copy_nonoverlapping(table_va as *const u8, image.as_mut_ptr(), 0xc000);
    }
    // 2. Rewrite the entries to self-referential rids.
    let handle_hi: u64 = 0x100u64 << 32;
    for (i, off) in [A_OFF, B_OFF, OUT_OFF].iter().enumerate() {
        let v = handle_hi | u64::from(ins.rid + *off as u32);
        image[0x1ba0 + i * 8..][..8].copy_from_slice(&v.to_le_bytes());
    }
    // SAFETY: ins.va is the kext mapping of the inserted region resource.
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), ins.va as *mut u8, 0xc000);
    }
    println!("table image + self-referential entries written into inserted region");

    // 3. Stage a / b / out-sentinel.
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
    }
    println!("staged a={{7}} b={{10,20,30,40}} out-sentinel={{999}} in the inserted region");

    // 4. Relink the six references to the inserted region's rid.
    let table_cap_rid = (NATIVE_CALLS[33].cap0 & 0xFFFF_FFFF) as u32;
    let entry_ref = table_cap_rid.wrapping_add(0x1ba0);
    let mut hits = 0usize;
    for &(cap, live, len) in session.mem_targets() {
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
            // SAFETY: same mapping.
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

    // 5. Baseline dispatch.
    session
        .dispatch(&DispatchOptions::default())
        .expect("dispatch");
    std::thread::sleep(Duration::from_millis(300));

    // 6. Read the out slot in the inserted region.
    let mut spot = vec![0u8; 16];
    // SAFETY: same mapping.
    unsafe {
        std::ptr::copy_nonoverlapping(
            (ins.va + OUT_OFF as u64) as *const u8,
            spot.as_mut_ptr(),
            16,
        );
    }
    let got = floats(&spot);
    println!("\nRESULT: ins.va+{OUT_OFF:#x} = {got:?}");
    if got == vec![17.0, 27.0, 37.0, 47.0] {
        println!(
            "FULL UNLOCK — the kernel read a/b and wrote out through bindings\n\
             resolved to the fresh inserted region. dxdirect owns a bindable\n\
             128 KiB GPU region end to end (setup-phase insertion + authored\n\
             table + content-reference relink)."
        );
    } else if got == vec![999.0; 4] {
        println!("sentinel INTACT — the kernel wrote nowhere (entries unused?)");
    } else if got == vec![0.0; 4] {
        println!("kernel wrote ZEROS (entries resolved to nothing)");
    } else {
        println!("unexpected output");
    }
}