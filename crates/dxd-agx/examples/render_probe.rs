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
    for w in args.windows(2) {
        if w[0] == "--patch" {
            for spec in w[1].split(',') {
                let (off, bytes) = spec.split_once('=').unwrap_or_else(|| {
                    panic!("bad --patch spec {spec}, want OFF=HEXBYTES")
                });
                let off = usize::from_str_radix(off.trim_start_matches("0x"), 16)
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
                patches.push((off, data));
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
        }
    }
    eprintln!("applied {applied} patch(es) to the library region");

    let events: Vec<CapEvent> = events
        .into_iter()
        .filter(|e| !matches!(e, CapEvent::Memory(m) if m.kind == CAP_MEMORY_EXPECTED))
        .collect();

    let mut session = RenderSession::open().expect("open AGX");
    session
        .execute_events(&events)
        .expect("execute patched capture");
    std::thread::sleep(Duration::from_millis(100));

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