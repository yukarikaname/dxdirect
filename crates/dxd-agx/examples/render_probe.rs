#![cfg(target_os = "macos")]
// Research probe: patch arbitrary bytes in the tri_m6.cap shader-library
// region (0x104d0c000) before a one-shot render, then print the live 8x8
// output view. Used to identify which captured program container is live
// (e.g. the VS colour constant) by byte surgery.
//
// Run (one shot, external watchdog):
//   cargo run -q -p dxd-agx --example render_probe --features agx-examples -- \
//     --patch 0x7a8=00000000,0x8cc=00000000
//
// Without --patch this reproduces the captured baseline (red 64/64).
use dxd_agx::cap::{self, CapEvent, CAP_MEMORY_EXPECTED, CAP_MEMORY_RESOURCE};
use dxd_agx::render_session::RenderSession;
use std::time::Duration;

const LIBRARY_VA: u64 = 0x104d0c000;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut patches: Vec<(usize, Vec<u8>)> = Vec::new();
    // Patches against ANY memory region: --pmem ADDR=OFF=HEXBYTES[,OFF=HEX...]
    // (ADDR selects the region; the library region defaults for --patch).
    let mut pmem: Vec<(u64, Vec<(usize, Vec<u8>)>)> = Vec::new();
    for w in args.windows(2) {
        if w[0] == "--patch" || w[0] == "--pmem" {
            let to_pmem = w[0] == "--pmem";
            for spec in w[1].split(',') {
                // --pmem spec: ADDR=OFF=HEXBYTES ; --patch spec: OFF=HEXBYTES
                let (region, off_s, bytes) = if to_pmem {
                    let mut it = spec.splitn(3, '=');
                    let a = it.next().unwrap_or("");
                    let o = it.next().unwrap_or("");
                    let b = it.next().unwrap_or("");
                    (
                        u64::from_str_radix(a.trim_start_matches("0x"), 16)
                            .expect("bad region address"),
                        o,
                        b,
                    )
                } else {
                    let (o, b) = spec.split_once('=').unwrap_or_else(|| {
                        panic!("bad --patch spec {spec}, want OFF=HEXBYTES")
                    });
                    (LIBRARY_VA, o, b)
                };
                if bytes.is_empty() {
                    panic!("bad patch spec {spec}, want [ADDR=]OFF=HEXBYTES");
                }
                let off = usize::from_str_radix(off_s.trim_start_matches("0x"), 16)
                    .expect("bad offset");
                let mut data = Vec::new();
                let h = bytes.as_bytes();
                let mut i = 0;
                while i + 1 < h.len() {
                    data.push(u8::from_str_radix(
                        std::str::from_utf8(&h[i..i + 2]).unwrap(),
                        16,
                    )
                    .expect("bad hex"));
                    i += 2;
                }
                if to_pmem {
                    match pmem.iter_mut().find(|(a, _)| *a == region) {
                        Some((_, p)) => p.push((off, data)),
                        None => pmem.push((region, vec![(off, data)])),
                    }
                } else {
                    patches.push((off, data));
                }
            }
        }
    }

    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../backends/agx/refs/tri_m6.cap"
    );
    let raw = std::fs::read(path).expect("read capture");
    let mut events = cap::parse(&raw).expect("parse capture");

    let mut applied = 0;
    for event in &mut events {
        if let CapEvent::Memory(mem) = event {
            if mem.kind == CAP_MEMORY_RESOURCE && mem.address == LIBRARY_VA {
                for (off, data) in &patches {
                    assert!(
                        off + data.len() <= mem.data.len(),
                        "patch out of range"
                    );
                    mem.data[*off..*off + data.len()].copy_from_slice(data);
                    applied += 1;
                }
            }
            for (region, rp) in &pmem {
                if mem.address == *region {
                    for (off, data) in rp {
                        assert!(
                            off + data.len() <= mem.data.len(),
                            "pmem patch out of range in region {region:#x}"
                        );
                        mem.data[*off..*off + data.len()].copy_from_slice(data);
                        applied += 1;
                    }
                }
            }
        }
    }
    eprintln!("applied {applied} patch(es)");

    // Snapshot the captured region contents for the post-render diff.
    let snap: Vec<(u64, Vec<u8>)> = events
        .iter()
        .filter_map(|e| match e {
            CapEvent::Memory(m) if m.kind == CAP_MEMORY_RESOURCE => {
                Some((m.address, m.data.clone()))
            }
            _ => None,
        })
        .collect();

    let events: Vec<CapEvent> = events
        .into_iter()
        .filter(|e| !matches!(e, CapEvent::Memory(m) if m.kind == CAP_MEMORY_EXPECTED))
        .collect();

    let mut session = RenderSession::open().expect("open AGX");
    session
        .execute_events(&events)
        .expect("execute patched capture");
    std::thread::sleep(Duration::from_millis(100));

    // --dump-diff: read every captured region back from the LIVE session
    // and report what the kext wrote into user-visible memory during
    // replay (rebuilt execution records would show up here).
    if args.iter().any(|a| a == "--dump-diff") {
        let mut total = 0;
        for (va, data) in &snap {
            let live = match session.read_region(*va, 0, data.len()) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("{va:#x}: read failed: {e}");
                    continue;
                }
            };
            let mut diffs = Vec::new();
            for (i, (a, b)) in live.iter().zip(data.iter()).enumerate() {
                if a != b {
                    diffs.push((i, *b, *a));
                }
            }
            if !diffs.is_empty() {
                total += diffs.len();
                println!(
                    "{va:#x}: {} differing byte(s), first 16:",
                    diffs.len()
                );
                for (i, before, after) in diffs.iter().take(16) {
                    println!(
                        "  +{i:#06x}: {:02x} -> {:02x}",
                        before, after
                    );
                }
            }
        }
        println!("dump-diff: {total} differing byte(s) across {} region(s)", snap.len());
    }

    // Output view: 8x8 BGRA8 at OutputHeap 0x104d30000 + 0x200 (view #05).
    let bytes = session
        .read_region(0x104d30000, 0x200, 8 * 8 * 4)
        .expect("read output view");
    println!("8x8 BGRA8 output view:");
    for row in 0..8 {
        let line: Vec<String> = (0..8)
            .map(|col| {
                let o = 4 * (row * 8 + col);
                format!(
                    "{:02x}{:02x}{:02x}{:02x}",
                    bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]
                )
            })
            .collect();
        println!("  {}", line.join(" "));
    }
    let red = bytes
        .chunks(4)
        .filter(|p| *p == [0x00, 0x00, 0xff, 0xff])
        .count();
    println!("red pixels: {red}/64");
}