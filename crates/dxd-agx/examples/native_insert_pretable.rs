#![cfg(target_os = "macos")]
// The "snapshot at binding-table creation" hypothesis, decisive test:
// insert a region clone at after_step=32 — after the last stream creation,
// BEFORE the binding-table creation (call [33], the final call). If the
// kext builds the rid-resolution map when the table is created, the
// inserted region registers (BINDABLE); the step-33 probe showed creations
// after the table do not.
//
// Cost: the table's rid shifts (captured 0xe0000 -> next free). The table
// is referenced from two restored images (full byte-stride scan of the
// capture): shmem#2 (0x10b5fc000) holds five u64 binding handles
// {0x100<<32 | table_rid+off} at +0x1cc..+0x1fc, and stream#23
// (0x10b608000) holds the raw entry pointer 0xe1ba0 at +0x2 (UNALIGNED —
// a 4-stride scan misses it). Both images are CPU-writable and NOT
// restored by dispatch (they are not the CDM), so the probe relinks them
// to the live table rid before submitting.
//
// Then: stage {100,200,300,400} at inserted_va+0x1000, redirect binding
// slot 1 -> inserted_rid+0x1000, dispatch the add kernel:
//   out = {101,202,303,404} -> BINDABLE (hypothesis confirmed)
//   out = {1,2,3,4}         -> rid resolved to ZERO (window closed earlier)
//   out = {11,22,33,44}     -> redirect not applied / relink failed
//
// Run: cargo run -p dxd-agx --example native_insert_pretable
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

fn main() {
    let insertions = [InsertRegion {
        after_step: 32,
        clone_call: 2,
        patches: Vec::new(),
    }];
    let mut session =
        NativeSession::setup_with_insertions(false, &[], &insertions)
            .expect("setup with after-step-32 insertion");

    let ins = session
        .inserted_regions()
        .first()
        .expect("insertion fired")
        .clone();
    println!(
        "inserted region: rid={:#x} va={:#x} size={:#x} tokens={:#x}/{:#x}",
        ins.rid, ins.va, ins.size, ins.token30, ins.token38
    );

    // The binding-table creation is call [33] (the last one).
    let table_cap_rid = (NATIVE_CALLS[33].cap0 & 0xFFFF_FFFF) as u32;
    let table_live_rid = session.live_rid(33);
    println!(
        "table: captured rid={table_cap_rid:#x} live rid={table_live_rid:#x}{}",
        if table_live_rid == table_cap_rid { " (UNSHIFTED)" } else { " (shifted)" }
    );
    if table_live_rid == 0 {
        println!("no live table rid — aborting");
        return;
    }

    // Stage the pattern at ins.va+0x1000.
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

    // Relink with surgical rules. A plain range scan is NOT safe: the
    // shader library contains code bytes that happen to fall in the rid
    // range, and shmem#1 has an unaligned straddle hit — patching either
    // would corrupt live data. The real table references (full byte-stride
    // scan of the capture) are exactly two kinds:
    //   rule 1: u64 binding handles {0x100<<32 | table_rid+off} — five of
    //           them in shmem#2 (0x10b5fc000) at +0x1cc..+0x1fc;
    //   rule 2: the raw u32 table_rid+0x1ba0 (the entry pointer) inside
    //           stream#23's packed command structure (0x10b608000 +0x2,
    //           `11 05 [u32] 11 07 ...`) — UNALIGNED (align2), which is
    //           why a 4-stride scan misses it.
    //
    // SELF_TABLE=1 retargets the references at the INSERTED region instead
    // of the (shifted, evidently unresolvable) table rid, after copying the
    // table image into it — the direct test of "is an inserted region's rid
    // resolvable?" (the table_path probe proved references are live).
    let self_table = std::env::var_os("SELF_TABLE").is_some();
    let target_rid = if self_table { ins.rid } else { table_live_rid };
    if self_table {
        // Copy the table image (entries point at the region rids — valid in
        // any session) into the inserted region.
        let table_va = session.live_va(NATIVE_CALLS[33].cap8);
        let mut image = vec![0u8; 0xc000];
        // SAFETY: table_va is the kext mapping of the table resource.
        unsafe {
            std::ptr::copy_nonoverlapping(table_va as *const u8, image.as_mut_ptr(), 0xc000);
        }
        // SAFETY: ins.va is the kext mapping of the inserted region.
        unsafe {
            std::ptr::copy_nonoverlapping(image.as_ptr(), ins.va as *mut u8, 0xc000);
        }
        println!("\n[self-table mode] copied table image -> inserted region {:#x}", ins.rid);
    }
    let table_size: u32 = 0xc000;
    let handle_hi: u64 = 0x100u64 << 32;
    let entry_ref = table_cap_rid.wrapping_add(0x1ba0);
    let mut hits = 0usize;
    for &(cap, live, len) in session.mem_targets() {
        // Rule 1: u64 handles, byte stride.
        let mut off = 0;
        while off + 8 <= len {
            // SAFETY: live is the kext mapping of the restored resource
            // (len bytes); off+8 <= len.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u64) };
            if v & 0xFFFF_FFFF_0000_0000 == handle_hi {
                let rid = (v & 0xFFFF_FFFF) as u32;
                if rid >= table_cap_rid && rid < table_cap_rid + table_size {
                    let newv = handle_hi | u64::from(target_rid + (rid - table_cap_rid));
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
        // Rule 2: raw u32 exact match on the known entry pointer.
        let mut off = 0;
        while off + 4 <= len {
            // SAFETY: same mapping; off+4 <= len.
            let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u32) };
            if v == entry_ref {
                let newv = target_rid.wrapping_add(0x1ba0);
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
    println!("relink hits: {hits} (expect 6: 5 handles + 1 raw)");

    // Dispatch modes:
    //   SENTINEL=1 — did the kernel run AT ALL? Redirect a and out into
    //     region20 (proven resolvable): stage a={7,7,7,7} at region20+0x1000,
    //     sentinel {999,999,999,999} at region20+0x2000, slot2 -> the
    //     sentinel spot, slot1 stays captured b {10,20,30,40}.
    //       region20+0x2000 == {999..} -> kernel never ran (job rejected)
    //       region20+0x2000 == {17,27,37,47} -> table FOUND, kernel ran
    //       region20+0x2000 == {0,0,0,0} -> kernel ran, wrote zeros
    //     (table found but entries resolved to nothing)
    //   NO_REDIRECT=1 — baseline add, no redirect (expect {11,22,33,44}).
    //   default — slot 1 (b) -> inserted rid + 0x1000.
    let sentinel = std::env::var_os("SENTINEL").is_some();
    let no_redirect = std::env::var_os("NO_REDIRECT").is_some();
    let (bind_slots, expected): (Vec<(u32, u32)>, Vec<u8>) = if sentinel {
        let r20 = session.region20_rid();
        println!("\n[sentinel mode] region20 rid={r20:#x}");
        // SAFETY: region20_live is the kext mapping of region #20.
        unsafe {
            std::ptr::copy_nonoverlapping(
                f32_bytes(&[7.0, 7.0, 7.0, 7.0]).as_ptr(),
                (session.region20_live() + 0x1000) as *mut u8,
                16,
            );
            std::ptr::copy_nonoverlapping(
                f32_bytes(&[999.0; 4]).as_ptr(),
                (session.region20_live() + 0x2000) as *mut u8,
                16,
            );
        }
        (
            vec![(0, r20 + 0x1000), (2, r20 + 0x2000)],
            f32_bytes(&[17.0, 27.0, 37.0, 47.0]),
        )
    } else if no_redirect {
        println!("\n[control mode] NO_REDIRECT — baseline add expected");
        (Vec::new(), f32_bytes(&[11.0, 22.0, 33.0, 44.0]))
    } else {
        (vec![(1, ins.rid + 0x1000)], f32_bytes(&[101.0, 202.0, 303.0, 404.0]))
    };
    let opts = DispatchOptions {
        bind_slots,
        ..Default::default()
    };
    session.dispatch(&opts).expect("dispatch");
    if sentinel {
        // Give the kext a moment, then read the job's completion record —
        // a non-zero status is the direct error signal for the rejection.
        std::thread::sleep(Duration::from_millis(500));
        let notes = session.drain_notifications_verbose();
        println!("notifications after dispatch: {}", notes.len());
        for (i, note) in notes.iter().enumerate() {
            let (start, end, status) = *note;
            println!(
                "  note[{i}]: start={start:#x} end={end:#x} dur={}us status={status:#x}{}",
                (end.wrapping_sub(start)) / 1000,
                if status != 0 { "  <-- ERROR" } else { "" }
            );
        }
        // Read region20+0x2000 directly (the kernel's out target here).
        let mut spot = vec![0u8; 16];
        // SAFETY: region20_live is the kext mapping of region #20.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (session.region20_live() + 0x2000) as *const u8,
                spot.as_mut_ptr(),
                16,
            );
        }
        let got = floats(&spot);
        println!("\nRESULT: region20+0x2000 = {got:?}");
        if got == vec![999.0; 4] {
            println!(
                "  -> sentinel INTACT: the kernel never ran (job rejected \
                 before execution — table not found?)"
            );
        } else if got == vec![17.0, 27.0, 37.0, 47.0] {
            println!(
                "  -> TABLE FOUND, kernel RAN (a+b written to region20). \
                 The relink works; the original failure was the out path."
            );
        } else if got == vec![0.0; 4] {
            println!(
                "  -> kernel RAN but wrote ZEROS (table found, entries \
                 resolved to nothing)"
            );
        } else {
            println!("  -> unexpected output");
        }
        return;
    }
    match session.poll_output(&expected, Duration::from_secs(5)) {
        Ok(true) => println!(
            "\nRESULT: BINDABLE — hypothesis CONFIRMED: the rid map snapshots \
             at binding-table creation; insert before it + relink the stream \
             reference. Fresh-resource path OPEN."
        ),
        Ok(false) => {
            let actual = session.read_output(16).unwrap_or_default();
            println!("\nRESULT: not bindable. GPU output: {:?}", floats(&actual));
            println!("  [1,2,3,4] = rid resolved to ZERO (window closed before call 33)");
            println!("  [11,22,33,44] = redirect not applied (relink failed?)");
        }
        Err(e) => println!("\npoll error: {e}"),
    }
}