#![cfg(target_os = "macos")]
// Probe: can any desc field pull a LATE creation back into the replay's
// binding family? The captured regions #2 and #20 have byte-identical descs
// and both are bindable; late clones get a different OUT token family
// (o30 0x4b8a3b2a / o38 0x1d56e7 vs the replay's 0x26c693xx / 0x95b5x),
// which correlates with their unbindability. This matrix varies one desc
// field per clone and prints the OUT identity fields. CREATION-ONLY — no
// dispatch ever (unvalidated rids poison the native path for minutes).
//
// Run: cargo run -p dxd-agx --example native_bind_family
use dxd_agx::native::NativeSession;
use dxd_agx::native_ops::NATIVE_CALLS;

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

struct Variant {
    name: &'static str,
    /// Which captured call to clone (NATIVE_CALLS index).
    call: usize,
    /// (desc offset, replacement u64) — one field varied per variant.
    patch: Option<(usize, u64)>,
}

fn main() {
    let session = NativeSession::setup(false).expect("session setup");

    // Locate the captured calls: #2 = region (3rd 0x09), #1 = second 0x430,
    // #22 = first command stream (first 0x18000 type).
    let mut idx_09 = Vec::new();
    for (i, c) in NATIVE_CALLS.iter().enumerate() {
        if c.selector == 9 {
            idx_09.push(i);
        }
    }
    let call_region = idx_09[2];
    let call_small = idx_09[1];
    let call_stream = idx_09
        .iter()
        .copied()
        .find(|&i| {
            NATIVE_CALLS[i]
                .sin
                .map(|s| u32_at(s, 8) == 0x18000)
                .unwrap_or(false)
        })
        .expect("a 0x18000 stream creation");

    let variants = [
        Variant { name: "C0 clone#2 (control)", call: call_region, patch: None },
        Variant { name: "C1 flags-0x01000000", call: call_region, patch: Some((0x10, 0x00000101)) },
        Variant { name: "C2 type2=0x1808000000", call: call_region, patch: Some((0x58, 0x1808000000)) },
        Variant { name: "C3 class=0", call: call_region, patch: Some((0x30, 0)) },
        Variant { name: "C4 parent=0x80", call: call_region, patch: Some((0x00, 0x80)) },
        Variant { name: "C5 size=0x1000", call: call_region, patch: Some((0x48, 0x1000)) },
        Variant { name: "C6 clone#1 (0x430)", call: call_small, patch: None },
        Variant { name: "C7 clone stream", call: call_stream, patch: None },
    ];

    println!(
        "{:<24} {:>10} {:>5} {:>12} {:>10}  family",
        "variant", "rid", "o24", "o30", "o38"
    );
    for v in &variants {
        let mut sin = session.remapped_sin(v.call);
        if let Some((off, val)) = v.patch {
            if off + 8 <= sin.len() {
                sin[off..off + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
        let out = match session.call_sin(9, &sin, 88) {
            Ok(o) => o,
            Err(e) => {
                println!("{:<24} CREATE FAILED: {e}", v.name);
                continue;
            }
        };
        let rid = u64_at(&out, 0) & 0xFFFF_FFFF;
        let o24 = u32_at(&out, 0x24);
        let o30 = u64_at(&out, 0x30);
        let o38 = u64_at(&out, 0x38);
        // Replay family: o30 in 0x26c69xxx/0x27c69xxx, o38 in 0x95bxx.
        let family = if (0x26000000..0x28000000).contains(&(o30 as u32))
            && (0x90000..0xa0000).contains(&(o38 as u32))
        {
            "REPLAY"
        } else if o30 == 0 && o38 == 0 {
            "zero"
        } else {
            "late"
        };
        println!(
            "{:<24} {rid:#10x} {o24:>5} {o30:#12x} {o38:#10x}  {family}",
            v.name
        );
    }
}