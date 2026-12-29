//! Probe the machine's AGX IOKit path: which accelerator services resolve,
//! open the first one, report the parsed chip + family capability matrix,
//! and the kext build date. Evidence tool for ADR-0005 / M1 — macOS only.

#[cfg(target_os = "macos")]
fn main() {
    println!("AGX chip family scan (IORegistry class AGXAccelerator):");
    let dynamic = dxd_agx::enumerate_agx_services();
    if dynamic.is_empty() {
        println!("  (none found)");
    }
    for (name, chip) in &dynamic {
        match chip {
            Some(chip) => {
                let c = chip.capabilities();
                println!(
                    "  [found] {name:<28} {} / {} gen, USC {}, open={} bo={} hal300_render={} g18g_replay={}",
                    chip.generation.family(),
                    chip.generation.tag(),
                    chip.generation.usc_generation(),
                    c.device_open,
                    c.buffer_alloc,
                    c.hal300_render,
                    c.g18g_capture_replay
                );
            }
            None => println!("  [found] {name:<28} (unknown chip naming scheme)"),
        }
    }

    println!("Static probe list (fallback):");
    let mut any = false;
    for (name, present) in dxd_agx::probe_services() {
        println!("  {} {name}", if present { "[found]" } else { "[absent]" });
        any |= present;
    }
    if !any && dynamic.is_empty() {
        eprintln!("no known AGXAccelerator* service on this machine");
        std::process::exit(1);
    }
    match dxd_agx::AgxDevice::open() {
        Ok(device) => {
            eprintln!("trace: open() returned Ok");
            println!(
                "opened {} (client type 0x{:X})",
                device.service_name(),
                dxd_agx::AGX_SERVICE_TYPE
            );
            match device.chip() {
                Some(chip) => println!(
                    "chip: {} family, {} (USC gen {})",
                    chip.generation.family(),
                    chip.generation.tag(),
                    chip.generation.usc_generation()
                ),
                None => println!("chip: unknown naming scheme"),
            }
            println!("kext build date: {}", device.build_date());
            println!("comm page: 0x{:012x}", device.comm_page_address());
            println!(
                "init sequence: UNKD + comm page + UNK2/UNK0/UNK5/GET_VERSION/UNK100 + USC profile init: OK"
            );
        }
        Err(err) => {
            eprintln!("device open failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("dxd-agx is macOS-only (IOKit)");
    std::process::exit(1);
}
