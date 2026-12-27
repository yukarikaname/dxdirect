#![cfg(target_os = "macos")]
// Stage 1 of the binding-table hypothesis (NOTES: "creation CONTEXT decides
// the binding domain"): can a NEW binding table (clone of creation #28,
// type 0x19b80) be created LATE (post-setup)? If yes, stage 2 tests whether
// the kext switches the active table — which would make late-created
// regions bindable via a self-authored table.
//
// CREATION-ONLY — no dispatch (safe).
//
// Run: cargo run -p dxd-agx --example native_table_late
use dxd_agx::native::NativeSession;
use dxd_agx::native_ops::NATIVE_CALLS;

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn main() {
    let session = NativeSession::setup(false).expect("setup");

    // The captured binding-table creation: type 0x19b80 at desc +0x08.
    let table_idx = NATIVE_CALLS
        .iter()
        .position(|c| {
            c.selector == 9
                && c.sin
                    .map(|s| s.len() >= 0x10 && u32_at(s, 8) == 0x19b80)
                    .unwrap_or(false)
        })
        .expect("binding-table creation");
    println!("binding-table creation at NATIVE_CALLS[{table_idx}]");

    // Late clones of the table creation.
    for round in 0..2 {
        let out = match session.call_sin(9, &session.remapped_sin(table_idx), 88) {
            Ok(o) => o,
            Err(e) => {
                println!("[table clone {round}] CREATE FAILED: {e}");
                continue;
            }
        };
        let rid = u64_at(&out, 0) & 0xFFFF_FFFF;
        let va = u64_at(&out, 8);
        let o24 = u32_at(&out, 0x24);
        let o30 = u64_at(&out, 0x30);
        let o38 = u64_at(&out, 0x38);
        let range = u64_at(&out, 0x28);
        println!(
            "[table clone {round}] rid={rid:#x} va={va:#x} range={range:#x} o24={o24} o30={o30:#x} o38={o38:#x}"
        );
    }

    // For reference: a late REGION clone in the same session (the family
    // matrix showed regions clone fine late — rid 0xf0000-class).
    let out = session.clone_creation(2).expect("region clone");
    println!(
        "[region clone] rid={:#x} va={:#x}",
        u64_at(&out, 0) & 0xFFFF_FFFF,
        u64_at(&out, 8)
    );
}