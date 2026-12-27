#![cfg(target_os = "macos")]
// Probe: the +0x60 desc cookie appears to be the kext's creation dedup key
// (clones with the original cookie return the cached rid). Try cookie
// variants on a child creation pointing at our own cloned region's VA and
// see which (if any) yields a fresh rid the GPU resolves to our data.
//
// Run: cargo run -p dxd-agx --example native_own_resource
use dxd_agx::native::{DispatchOptions, NativeSession};
use dxd_agx::native_ops::NATIVE_CALLS;
use std::time::Duration;

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn f32_bytes(vals: &[f32; 4]) -> Vec<u8> {
    vals.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn main() {
    let session = NativeSession::setup(false).expect("session setup");

    // Clone the region creation; dump the full OUT for field study.
    let out = session.clone_creation(2).expect("clone region creation");
    let own_va = u64_at(&out, 8);
    println!("region clone OUT ({} bytes):", out.len());
    for off in (0..out.len()).step_by(8) {
        let end = (off + 8).min(out.len());
        let hex: Vec<String> = out[off..end].iter().map(|b| format!("{b:02x}")).collect();
        println!("  +{off:02x}: {}  u64={:#x}", hex.join(" "), u64_at(&out, off));
    }
    let pattern = [100.0f32, 200.0, 300.0, 400.0];
    unsafe {
        std::ptr::copy_nonoverlapping(f32_bytes(&pattern).as_ptr(), own_va as *mut u8, 16);
    }
    println!("pattern written to own_va={own_va:#x}");

    // The slot-0 child creation (0xc30, captured parent base = region VA).
    const REGION_CAPTURED: u64 = 0x10b5a4000;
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
    let orig_cookie = u64_at(&session.remapped_sin(child_idx), 0x60);
    println!("child idx={child_idx} original cookie={orig_cookie:#x}");

    let mut session = session;
    let expected = f32_bytes(&[101.0, 202.0, 303.0, 404.0]);
    for (label, cookie) in [
        ("orig", orig_cookie),
        ("zero", 0u64),
        ("fresh", 0x1122334455667788u64),
        ("fresh2", 0x99aabbccddeeef00u64),
    ] {
        let mut child_sin = session.remapped_sin(child_idx);
        child_sin[0x38..0x40].copy_from_slice(&own_va.to_le_bytes());
        child_sin[0x40..0x48].copy_from_slice(&own_va.to_le_bytes());
        child_sin[0x60..0x68].copy_from_slice(&cookie.to_le_bytes());
        let child_out = match session.call_sin(9, &child_sin, 88) {
            Ok(o) => o,
            Err(e) => {
                println!("[{label}] child creation failed: {e}");
                continue;
            }
        };
        let handle = u64_at(&child_out, 0);
        let rid = (handle & 0xFFFF_FFFF) as u32;
        println!(
            "[{label}] cookie={cookie:#x} -> handle={handle:#x} rid={rid:#x} gpu_va={:#x} gpu_va2={:#x}",
            u64_at(&child_out, 8),
            u64_at(&child_out, 16)
        );
        session
            .dispatch(&DispatchOptions {
                bind_slots: vec![(1, rid)],
                ..Default::default()
            })
            .expect("dispatch");
        match session.poll_output(&expected, Duration::from_secs(3)) {
            Ok(true) => println!("[{label}] PASS — GPU read our own resource!"),
            Ok(false) => {
                let actual = session.read_output(16).unwrap_or_default();
                let floats: Vec<f32> = actual
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                println!("[{label}] output {floats:?}");
            }
            Err(e) => println!("[{label}] poll error: {e}"),
        }
    }
}