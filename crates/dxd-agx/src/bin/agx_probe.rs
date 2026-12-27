//! Probe the machine's AGX IOKit path: which accelerator services resolve,
//! open the first one, and report the kext build date. Evidence tool for
//! ADR-0005 / M1 — runs on macOS only.

#[cfg(target_os = "macos")]
fn main() {
    println!("AGX service probe (dxd-agx):");
    let mut any = false;
    for (name, present) in dxd_agx::probe_services() {
        println!("  {:8} {}", if present { "[found]" } else { "[absent]" }, name);
        any |= present;
    }
    if !any {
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
            println!("kext build date: {}", device.build_date());
            println!("comm page: 0x{:012x}", device.comm_page_address());
            println!("init sequence: UNKD + comm page + UNK2/UNK0/UNK5/GET_VERSION/UNK100 + USC profile init: OK");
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
