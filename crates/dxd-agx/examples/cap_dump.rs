#![cfg(target_os = "macos")]
// Research tool: dump every memory region of a capture to files so the
// app-level command streams (kernel commands, shmem directories, render
// streams) can be inspected offline. Used for the M2 wire-format RE
// (NOTES "command-buffer wiring").
//
// Run: cargo run -q -p dxd-agx --example cap_dump --features agx-examples -- \
//        PATH.cap OUTDIR
use dxd_agx::cap::{self, CapEvent, CAP_MEMORY_EXPECTED, CAP_MEMORY_RESOURCE, CAP_MEMORY_TRAP_AUX};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: cap_dump PATH.cap OUTDIR");
        std::process::exit(2);
    }
    let raw = std::fs::read(&args[1]).expect("read capture");
    let events = cap::parse(&raw).expect("parse capture");
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).expect("mkdir");
    let mut n = 0;
    for event in &events {
        if let CapEvent::Memory(mem) = event {
            let kind = match mem.kind {
                CAP_MEMORY_RESOURCE => "res",
                CAP_MEMORY_TRAP_AUX => "aux",
                CAP_MEMORY_EXPECTED => "exp",
                _ => "unk",
            };
            let path = out.join(format!("{:010x}.{}.{}.bin", mem.address, kind, n));
            std::fs::write(&path, &mem.data).expect("write region");
            println!(
                "{:010x} kind={} len={} -> {}",
                mem.address,
                mem.kind,
                mem.data.len(),
                path.display()
            );
            n += 1;
        }
    }
    println!("{n} region(s)");
}