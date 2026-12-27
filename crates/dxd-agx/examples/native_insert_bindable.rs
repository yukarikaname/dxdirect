#![cfg(target_os = "macos")]
// The decisive bindability probe: insert a region clone AFTER the last
// captured call (NATIVE_STEPS index 33, the binding-table creation) but
// BEFORE the memory restores — the only insertion point that shifts no
// captured rid, so every stream/table reference stays valid.
//
// Question: does the kext register the inserted region's rid in the
// binding domain (making it resolvable at dispatch), or is the registration
// window already closed by then?
//
// Test: stage {100,200,300,400} at inserted_va+0x1000, redirect binding
// slot 1 (b) -> inserted_rid+0x1000, dispatch the add kernel.
//   out = {101,202,303,404} -> BINDABLE (fresh-resource path open)
//   out = {1,2,3,4}         -> rid resolved to ZERO (unregistered; the
//                              safe read-zero class, no fault)
//   out = {11,22,33,44}     -> redirect not applied (captured b {10,20,30,40})
//
// Run: cargo run -p dxd-agx --example native_insert_bindable
use dxd_agx::native::{DispatchOptions, InsertRegion, NativeSession};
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
    let insertions = [InsertRegion {
        after_step: 33,
        clone_call: 2,
        patches: Vec::new(),
    }];
    let mut session =
        NativeSession::setup_with_insertions(false, &[], &insertions)
            .expect("setup with after-step-33 insertion");

    let ins = match session.inserted_regions().first() {
        Some(ins) => ins,
        None => {
            println!("insertion did not fire — check after_step semantics");
            return;
        }
    };
    println!(
        "inserted region: rid={:#x} va={:#x} size={:#x} tokens={:#x}/{:#x}",
        ins.rid, ins.va, ins.size, ins.token30, ins.token38
    );

    // Stage the pattern at ins.va+0x1000 (clone regions are CPU-writable).
    let pattern = f32_bytes(&[100.0, 200.0, 300.0, 400.0]);
    // SAFETY: ins.va is the kext mapping of the inserted region resource.
    unsafe {
        std::ptr::copy_nonoverlapping(pattern.as_ptr(), (ins.va + 0x1000) as *mut u8, 16);
    }
    let mut back = [0u8; 16];
    // SAFETY: same mapping.
    unsafe {
        std::ptr::copy_nonoverlapping((ins.va + 0x1000) as *const u8, back.as_mut_ptr(), 16);
    }
    println!("staged readback: {:?} (expect [100, 200, 300, 400])", floats(&back));

    // Redirect slot 1 (b) -> inserted rid + 0x1000; dispatch the add kernel.
    // a = region slot 0 = {1,2,3,4} (memory-restored), so expected out =
    // {101, 202, 303, 404} if the GPU reads the inserted region.
    let opts = DispatchOptions {
        bind_slots: vec![(1, ins.rid + 0x1000)],
        ..Default::default()
    };
    session.dispatch(&opts).expect("dispatch");

    let expected = f32_bytes(&[101.0, 202.0, 303.0, 404.0]);
    match session.poll_output(&expected, Duration::from_secs(5)) {
        Ok(true) => println!(
            "\nRESULT: BINDABLE — the GPU read the inserted region's data. \
             Fresh-resource bindability BROKEN OPEN via setup-phase insertion."
        ),
        Ok(false) => {
            let actual = session.read_output(16).unwrap_or_default();
            println!("\nRESULT: not bindable at this point. GPU output: {:?}", floats(&actual));
            println!("  [101,202,303,404] = staged pattern read;");
            println!("  [1,2,3,4] = rid resolved to ZERO (unregistered);");
            println!("  [11,22,33,44] = redirect not applied (captured b)");
        }
        Err(e) => println!("\npoll error: {e}"),
    }
}