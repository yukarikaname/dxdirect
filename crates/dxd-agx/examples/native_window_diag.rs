#![cfg(target_os = "macos")]
// The window-record v-region diagnostic.
//
// The stream's window records are (u, v) pairs (u even 0x00..0x0e,
// v ~ 0x14..0x22). The v offsets point into the binding table's HEAD —
// a region that is ALL ZEROS in every captured image (verified).
// Hypothesis: v is the offset of a uniform-window DESCRIPTOR the kext
// fills at dispatch time (from the creation descs / stream setup), and
// the kernel's loads/stores resolve through those descriptors.
//
// Test: dump the live table image's head (0x00..0x40) BEFORE and AFTER
// a baseline dispatch, plus the entry region (0x1b80..0x1c20). If the
// kext writes descriptors, the v region lights up with rid-class values
// (0x30000/0x58000/... handles); if not, v means something else.
//
// Run: cargo run -p dxd-agx --example native_window_diag
use dxd_agx::native::{DispatchOptions, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
use std::time::Duration;

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

fn read_table(session: &NativeSession, off: usize, len: usize) -> Vec<u8> {
    // The table image's live mapping via mem_targets (kind-1 restore).
    for &(cap, live, mlen) in session.mem_targets() {
        if cap == NATIVE_CALLS[33].cap8 && mlen >= off + len {
            // SAFETY: live maps the restored table image (mlen bytes).
            return unsafe {
                std::slice::from_raw_parts((live + off as u64) as *const u8, len).to_vec()
            };
        }
    }
    vec![0xEE; len]
}

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    println!("table head BEFORE dispatch (0x00..0x40):");
    println!("  {}", hexs(&read_table(&session, 0x00, 0x40)));
    println!("table entries BEFORE (0x1b80..0x1c20):");
    println!("  {}", hexs(&read_table(&session, 0x1b80, 0xa0)));

    session
        .dispatch(&DispatchOptions::default())
        .expect("dispatch");
    std::thread::sleep(Duration::from_millis(300));
    session.drain_notifications();

    println!("\ntable head AFTER dispatch (0x00..0x40):");
    println!("  {}", hexs(&read_table(&session, 0x00, 0x40)));
    println!("table entries AFTER (0x1b80..0x1c20):");
    println!("  {}", hexs(&read_table(&session, 0x1b80, 0xa0)));

    // Also scan the whole table head page for ANY non-zero 8-byte handle
    // {0x100<<32 | rid} outside the known entry region.
    let head = read_table(&session, 0x00, 0x200);
    let handle_hi: u64 = 0x100u64 << 32;
    println!("\nhandle-class u64s in table[0x00..0x200]:");
    let mut off = 0;
    let mut found = false;
    while off + 8 <= head.len() {
        let v = u64::from_le_bytes(head[off..off + 8].try_into().unwrap());
        if v & 0xFFFF_FFFF_0000_0000 == handle_hi && (v & 0xFFFF_FFFF) != 0 {
            println!("  +{off:#04x}: {v:#x}");
            found = true;
        }
        off += 1;
    }
    if !found {
        println!("  (none — the v region stays zero; descriptors live elsewhere)");
    }
}


