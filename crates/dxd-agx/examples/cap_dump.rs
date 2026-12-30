#![cfg(target_os = "macos")]
// Research tool: dump every memory region of a capture to files so the
// app-level command streams (kernel commands, shmem directories, render
// streams) can be inspected offline. Used for the M2 wire-format RE
// (NOTES "command-buffer wiring").
//
// Run: cargo run -q -p dxd-agx --example cap_dump --features agx-examples -- \
//        PATH.cap OUTDIR
use dxd_agx::cap::{self, CapEvent, CAP_MEMORY_EXPECTED, CAP_MEMORY_RESOURCE, CAP_MEMORY_TRAP_AUX};
use dxd_agx::render_template::NewResourceRequest;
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

    // --calls: dump every NEW_RESOURCE request decoded (resource-management RE)
    if args.iter().any(|a| a == "--calls") {
        for (i, event) in events.iter().enumerate() {
            match event {
                CapEvent::Call(call)
                    if call.selector == dxd_agx::cap::SEL_NEW_RESOURCE =>
                {
                    let req = NewResourceRequest::decode(&call.struct_in);
                    println!("#{i:02} sel={:02x} rc={}", call.selector, call.rc);
                    match req {
                        Some(r) => println!(
                            "     w0={:#x} type={:#06x} size={:#x} child={} coff={:#x} parent_va={:#x} child_va={:#x} parent_id={:#x} cfg={:#x} isize={:#x} mark30={}",
                            r.w0, r.type_code, r.size, r.is_child(), r.child_offset(),
                            r.parent_va, r.child_va, r.parent_id, r.config, r.internal_size, r.mark_30
                        ),
                        None => println!("     (undecodable struct_in {}B)", call.struct_in.len()),
                    }
                }
                CapEvent::Call(call)
                    if call.selector != dxd_agx::cap::SEL_NEW_RESOURCE =>
                {
                    println!(
                        "#{i:02} sel={:02x} rc={} scal_in={:x?} struct_in={}B cap_scalars={:x?}",
                        call.selector,
                        call.rc,
                        call.scal_in.iter().take(6).collect::<Vec<_>>(),
                        call.struct_in.len(),
                        call.cap_scalars.iter().take(6).collect::<Vec<_>>()
                    );
                    if call.struct_in.len() <= 0x480 {
                        for (o, chunk) in call.struct_in.chunks(16).enumerate() {
                            println!(
                                "     +{:#05x}: {}",
                                o * 16,
                                chunk.iter().map(|b| format!("{b:02x}"))
                                    .collect::<Vec<_>>().join(" ")
                            );
                        }
                    } else {
                        println!("     struct_in[0:64]: {}", call.struct_in[..64]
                            .iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "));
                    }
                }
                CapEvent::Trap(t) => {
                    println!(
                        "#{i:02} TRAP idx={} p1={:#x} p2={:#x} p3={:#x} p4={:#x} snap={}B rc={}",
                        t.trap_idx, t.p1, t.p2, t.p3, t.p4, t.snap.len(), t.expected_rc
                    );
                    println!(
                        "     snap: {}",
                        t.snap.iter().map(|b| format!("{b:02x}"))
                            .collect::<Vec<_>>().join(" ")
                    );
                }
                _ => {}
            }
        }
        return;
    }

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