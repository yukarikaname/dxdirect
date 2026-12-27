#![cfg(target_os = "macos")]
// Multi-insertion test: TWO fresh regions in one dispatch.
//
// native_insert_unlock proved one step-32 insertion yields a bindable
// 128 KiB region (self-referential table + relinked references). This asks
// the architecture question: do BOTH insertions register (the window closes
// at the table-creation call [33], and both fire before it), and can one
// dispatch bind a/b/out across TWO different inserted regions?
//
// Layout:
//   ins1: table image (self-referential entries) + a={7,7,7,7} at +0x1000
//   ins2: b={10,20,30,40} at +0x2000, out-sentinel={999,999,999,999} at +0x3000
//   entries: a -> ins1+0x1000, b -> ins2+0x2000, out -> ins2+0x3000
//   references -> ins1's rid (the table location)
//
// Expected: ins2+0x3000 == {17,27,37,47} — a cross-region binding dispatch.
//
// Run: cargo run -p dxd-agx --example native_insert_multi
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

fn main() {
    let insertions = [
        InsertRegion { after_step: 32, clone_call: 2, patches: Vec::new() },
        InsertRegion { after_step: 32, clone_call: 2, patches: Vec::new() },
    ];
    let mut session =
        NativeSession::setup_with_insertions(false, &[], &insertions)
            .expect("setup with two step-32 insertions");
    let ins = session.inserted_regions().to_vec();
    if ins.len() < 2 {
        println!("only {} insertions fired", ins.len());
        return;
    }
    for (i, r) in ins.iter().enumerate() {
        println!("ins{i}: rid={:#x} va={:#x} size={:#x}", r.rid, r.va, r.size);
    }
    let (ins1, ins2) = (ins[0].clone(), ins[1].clone());

    // Table image + self-referential cross-region entries into ins1.
    let table_va = session.live_va(NATIVE_CALLS[33].cap8);
    let mut image = vec![0u8; 0xc000];
    // SAFETY: table_va is the kext mapping of the table resource.
    unsafe {
        std::ptr::copy_nonoverlapping(table_va as *const u8, image.as_mut_ptr(), 0xc000);
    }
    let handle_hi: u64 = 0x100u64 << 32;
    let entries = [
        handle_hi | u64::from(ins1.rid + A_OFF as u32), // a -> ins1
        handle_hi | u64::from(ins2.rid + B_OFF as u32), // b -> ins2
        handle_hi | u64::from(ins2.rid + OUT_OFF as u32), // out -> ins2
    ];
    for (i, v) in entries.iter().enumerate() {
        image[0x1ba0 + i * 8..][..8].copy_from_slice(&v.to_le_bytes());
    }
    // SAFETY: ins1.va is the kext mapping of the first inserted region.
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), ins1.va as *mut u8, 0xc000);
    }

    // Stage a (ins1), b + out-sentinel (ins2).
    // SAFETY: both VAs are kext mappings of inserted regions.
    unsafe {
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[7.0, 7.0, 7.0, 7.0]).as_ptr(),
            (ins1.va + A_OFF as u64) as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[10.0, 20.0, 30.0, 40.0]).as_ptr(),
            (ins2.va + B_OFF as u64) as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[999.0; 4]).as_ptr(),
            (ins2.va + OUT_OFF as u64) as *mut u8,
            16,
        );
    }
    println!("staged cross-region a/b/out");

    // Relink the six references to ins1's rid (the table location).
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
                    let newv = handle_hi | u64::from(ins1.rid + (rid - table_cap_rid));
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
                let newv = ins1.rid.wrapping_add(0x1ba0);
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

    session
        .dispatch(&DispatchOptions::default())
        .expect("dispatch");
    std::thread::sleep(Duration::from_millis(300));

    let mut spot = vec![0u8; 16];
    // SAFETY: ins2.va mapping.
    unsafe {
        std::ptr::copy_nonoverlapping(
            (ins2.va + OUT_OFF as u64) as *const u8,
            spot.as_mut_ptr(),
            16,
        );
    }
    let got = floats(&spot);
    println!("\nRESULT: ins2.va+{OUT_OFF:#x} = {got:?}");
    if got == vec![17.0, 27.0, 37.0, 47.0] {
        println!(
            "MULTI-UNLOCK — both insertions registered; ONE dispatch bound\n\
             a (ins1) + b (ins2) + wrote out (ins2). Fresh-region budget\n\
             scales with the number of setup-phase insertions."
        );
    } else if got == vec![999.0; 4] {
        println!("sentinel INTACT — kernel wrote nowhere");
    } else {
        println!("unexpected / partial (ins2 unregistered?)");
    }
}