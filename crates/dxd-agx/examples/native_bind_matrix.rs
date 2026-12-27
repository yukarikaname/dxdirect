#![cfg(target_os = "macos")]
// Probe: what makes a 0xc30 child creation resolve to a FRESH rid (one the
// GPU binding domain will honor for our own data)?
//
// Known: children of the capture's region resolve rid = region_rid + offset;
// cloning a child with VAs re-pointed at a cloned region returns the
// ORIGINAL cached rid (0x30000) and the GPU reads the latched data.
// Hypotheses under test (desc fields): +0x00 parent handle (0x80 in the
// capture), +0x60 cookie (parent mapping?), +0x38/+0x40 VA lookup.
//
// Stage 1 prints the rid for each desc variant. Stage 2 dispatches the ones
// with a rid outside the original region's range and reports what the GPU
// actually reads.
//
// Run: cargo run -p dxd-agx --example native_bind_matrix
use dxd_agx::native::{DispatchOptions, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
use std::time::Duration;

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn f32_bytes(vals: &[f32; 4]) -> Vec<u8> {
    vals.iter().flat_map(|f| f.to_le_bytes()).collect()
}

const REGION_CAPTURED: u64 = 0x10b5a4000;
struct Variant {
    name: &'static str,
    // region-clone desc cookie override (None = captured cookie)
    region_cookie: Option<u64>,
    // child desc overrides
    child_parent_handle: Option<u64>, // +0x00
    child_cookie: Option<u64>,        // +0x60
    target_off: usize,                // +0x38 = own_va + target_off
}

fn main() {
    let session = NativeSession::setup(false).expect("session setup");

    // The slot-0 child creation descriptor.
    let child_idx = NATIVE_CALLS
        .iter()
        .position(|c| {
            c.selector == 9
                && c.sin
                    .map(|s| {
                        s.len() >= 0x48
                            && u64::from_le_bytes(s[0x40..0x48].try_into().unwrap())
                                == REGION_CAPTURED
                            && u32::from_le_bytes(s[0x14..0x18].try_into().unwrap()) == 0xc30
                    })
                    .unwrap_or(false)
        })
        .expect("slot-0 child creation not found");
    let child_base = session.remapped_sin(child_idx);
    let region_base = session.remapped_sin(2);
    let orig_child_parent = u64_at(&child_base, 0x00);
    println!("child base: +0x00={orig_child_parent:#x} +0x60={:#x}", u64_at(&child_base, 0x60));

    let variants = [
        Variant { name: "V1 handle=0", region_cookie: None, child_parent_handle: Some(0), child_cookie: None, target_off: 0 },
        Variant { name: "V2 fresh region cookie", region_cookie: Some(0xC001C001C001C001), child_parent_handle: None, child_cookie: Some(0xC001C001C001C001), target_off: 0 },
        Variant { name: "V3 child cookie=fresh", region_cookie: None, child_parent_handle: None, child_cookie: Some(0xC002C002C002C002), target_off: 0 },
        Variant { name: "V4 handle=0x81", region_cookie: None, child_parent_handle: Some(0x81), child_cookie: None, target_off: 0 },
        Variant { name: "V5 offset 0x100", region_cookie: None, child_parent_handle: None, child_cookie: None, target_off: 0x100 },
        // Control: target a fresh offset inside the ORIGINAL region (the
        // proven mechanism) — must yield 0x30000+0x400.
        Variant { name: "V6 control region+0x400", region_cookie: None, child_parent_handle: None, child_cookie: None, target_off: 0x1000 },
    ];

    let mut session = session;
    let pattern = [100.0f32, 200.0, 300.0, 400.0];
    let mut interesting: Vec<(String, u32, u64)> = Vec::new();

    for v in &variants {
        // Fresh region clone per variant (cookie override for V2).
        let mut region_sin = region_base.clone();
        if let Some(cookie) = v.region_cookie {
            region_sin[0x60..0x68].copy_from_slice(&cookie.to_le_bytes());
        }
        let rout = match session.call_sin(9, &region_sin, 88) {
            Ok(o) => o,
            Err(e) => {
                println!("[{}] region clone failed: {e}", v.name);
                continue;
            }
        };
        let own_rid = (u64_at(&rout, 0) & 0xFFFF_FFFF) as u32;
        let own_va = u64_at(&rout, 8);
        let _ = own_rid;
        // Write the pattern into the clone (CPU-writable, proven).
        unsafe {
            std::ptr::copy_nonoverlapping(f32_bytes(&pattern).as_ptr(), own_va as *mut u8, 16);
        }

        let mut child_sin = child_base.clone();
        if let Some(h) = v.child_parent_handle {
            child_sin[0x00..0x08].copy_from_slice(&h.to_le_bytes());
        }
        if let Some(cookie) = v.child_cookie {
            child_sin[0x60..0x68].copy_from_slice(&cookie.to_le_bytes());
        }
        let target = if v.name.starts_with("V6") {
            // control: original region + 0x1400 (remapped base via +0x40)
            u64_at(&child_base, 0x40) + 0x1400
        } else {
            own_va + v.target_off as u64
        };
        child_sin[0x38..0x40].copy_from_slice(&target.to_le_bytes());
        // keep +0x40 = captured base for V6, own_va base otherwise
        if !v.name.starts_with("V6") {
            child_sin[0x40..0x48].copy_from_slice(&own_va.to_le_bytes());
        }

        let cout = match session.call_sin(9, &child_sin, 88) {
            Ok(o) => o,
            Err(e) => {
                println!("[{}] child failed: {e}", v.name);
                continue;
            }
        };
        let rid = (u64_at(&cout, 0) & 0xFFFF_FFFF) as u32;
        println!(
            "[{}] region rid={own_rid:#x} va={own_va:#x} -> child rid={rid:#x} (target {target:#x})",
            v.name
        );
        if rid < 0x30000 || rid > 0x35000 {
            interesting.push((v.name.to_string(), rid, own_va));
        }
    }

    // Stage 2: dispatch for rids outside the original region's slot range.
    // GPU results land in microseconds; a fixed settle + single read keeps
    // the probe simple. Interpretation (a = captured {1,2,3,4}, b forced 0
    // at the default slot but slot 1 is redirected to `rid`):
    //   {101,202,303,404} -> GPU read OUR clone data (fresh binding works!)
    //   {11,22,33,44}     -> GPU read the latched region b
    //   {1,2,3,4}         -> rid resolved to zeroed memory
    //   {0,0,0,0}         -> dispatch/kernel did not run as expected
    println!("\n--- stage 2: GPU check for non-region rids ---");
    for (name, rid, _) in &interesting {
        session
            .dispatch(&DispatchOptions {
                bind_slots: vec![(1, *rid)],
                ..Default::default()
            })
            .expect("dispatch");
        std::thread::sleep(Duration::from_millis(300));
        let out = session.read_output(16).unwrap_or_default();
        let floats: Vec<f32> = out
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        println!("[{name}] rid={rid:#x} GPU output: {floats:?}");
    }
}