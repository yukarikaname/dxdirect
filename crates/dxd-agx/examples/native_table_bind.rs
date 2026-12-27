#![cfg(target_os = "macos")]
// Stage 2 of the binding-table hypothesis: does the kext switch the ACTIVE
// binding table to the most recently created 0x19b80 resource?
//
// Design (all rids in the safe classes):
//   1. late region clone -> late_rid, late_va; stage a={100,200,300,400},
//      b={7,7,7,7} there.
//   2. late binding-table clone (creation #28) -> new table VA; write
//      self-authored entries at +0x1ba0: slot0 -> late_rid, slot1 ->
//      late_rid+0x100, slot2 -> 0x30200 (the ORIGINAL proven out rid —
//      writes go to a known-good target).
//   3. baseline dispatch (no redirects; dispatch resets the ORIGINAL
//      table, never the new one).
//   4. read the original out slot. Outcomes:
//      {107,207,307,407} -> NEW TABLE ACTIVE + late rids RESOLVE
//                           (fresh-resource bindability BROKEN OPEN)
//      {11,22,33,44}     -> original table still active
//      {0,0,0,0}         -> new table active but late rids unresolvable
//                           (or kernel did not run)
//
// Run: cargo run -p dxd-agx --example native_table_bind
use dxd_agx::native::{DispatchOptions, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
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

    // 1. Late region + staged data.
    let rout = session.clone_creation(2).expect("region clone");
    let late_rid = (u64_at(&rout, 0) & 0xFFFF_FFFF) as u32;
    let late_va = u64_at(&rout, 8);
    // SAFETY: late_va is the kext mapping of the cloned region (0x20000).
    unsafe {
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[100.0, 200.0, 300.0, 400.0]).as_ptr(),
            late_va as *mut u8,
            16,
        );
        std::ptr::copy_nonoverlapping(
            f32_bytes(&[7.0, 7.0, 7.0, 7.0]).as_ptr(),
            (late_va + 0x100) as *mut u8,
            16,
        );
    }
    println!("late region: rid={late_rid:#x} va={late_va:#x} (a/b staged)");

    // 2. Late binding-table clone + self-authored entries.
    let table_idx = NATIVE_CALLS
        .iter()
        .position(|c| {
            c.selector == 9
                && c.sin
                    .map(|s| {
                        s.len() >= 0x10
                            && u32::from_le_bytes(s[8..12].try_into().unwrap()) == 0x19b80
                    })
                    .unwrap_or(false)
        })
        .expect("binding-table creation");
    let tout = session
        .call_sin(9, &session.remapped_sin(table_idx), 88)
        .expect("table clone");
    let table_va = u64_at(&tout, 8);
    let entries: [(u32, u32); 3] = [
        (0x1ba0, late_rid),                        // slot 0 (a)
        (0x1ba8, late_rid + 0x100),                // slot 1 (b)
        (0x1bb0, 0x30200),                         // slot 2 (out) — proven
    ];
    // SAFETY: table_va is the kext mapping of the cloned table resource
    // (0xc000 range); the entry offsets mirror the captured table layout.
    unsafe {
        for &(off, rid) in &entries {
            let v: u64 = (0x100u64 << 32) | u64::from(rid);
            std::ptr::copy_nonoverlapping(
                &v as *const u64 as *const u8,
                (table_va + off as u64) as *mut u8,
                8,
            );
        }
    }
    println!("late table: va={table_va:#x} (entries written: a/b -> late, out -> 0x30200)");

    // 3. Baseline dispatch.
    session.dispatch(&DispatchOptions::default()).expect("dispatch");

    // 4. Classify the outcome.
    let success = f32_bytes(&[107.0, 207.0, 307.0, 407.0]);
    let original = f32_bytes(&[11.0, 22.0, 33.0, 44.0]);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut out = vec![0u8; 16];
    loop {
        out = session.read_output(16).unwrap_or_default();
        if out == success || out == original || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = floats(&out);
    if got == vec![107.0, 207.0, 307.0, 407.0] {
        println!("PASS — NEW TABLE ACTIVE + LATE RID RESOLVES: fresh-resource bindability broken open!");
    } else if got == vec![11.0, 22.0, 33.0, 44.0] {
        println!("FAIL — original table still active (late table ignored)");
    } else {
        println!("INCONCLUSIVE — out = {got:?} (new table active, rids unresolvable? or no run)");
    }
    // Sanity: the late region's out slot must be untouched (writes went to
    // the original out rid).
    let late_out = unsafe {
        let mut b = vec![0u8; 16];
        std::ptr::copy_nonoverlapping((late_va + 0x200) as *const u8, b.as_mut_ptr(), 16);
        b
    };
    println!("late region +0x200 after dispatch: {:?}", floats(&late_out));
}