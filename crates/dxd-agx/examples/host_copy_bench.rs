#![cfg(target_os = "macos")]
// Host vs GPU bulk-copy throughput — the write-combined BO mapping question.
//
// The GPU copy path (v5.2) moves 128 KiB chunks through the kext fast path
// (~17 us submit each, session-parallel). The host fallback does ONE big
// memcpy between two BO CPU mappings. BO mappings are write-combined
// (fast writes, SLOW reads — the 2026-12-27 discovery), so the host path
// is NOT obviously faster; this measures both in the same process through
// the same submit machinery (product-level numbers, not internals).
//
// The host path is forced with an INELIGIBLE size (not a multiple of 4 —
// the GPU kernel writes whole threads), exercising the exact
// dstp.copy_from_slice(srcp) fallback.
//
// Run: cargo run -p dxd-agx --release --example host_copy_bench
use dxd_agx::AgxBackend;
use dxd_core::{Backend, BufferDesc, BufferUsage, Device};
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let agx = Arc::new(AgxBackend::new().expect("agx backend"));
    let dev = Device::new(agx.clone()).expect("device");
    let usage = BufferUsage::host();
    let size = 4 * 1024 * 1024usize;

    // GPU part: route copies through the GPU kernel proof path (the
    // product default is host memcpy — see set_gpu_copy_first).
    agx.set_gpu_copy_first(true);

    // GPU path (eligible size: %4 == 0, <= GPU_COPY_MAX).
    let src = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
    let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    dev.backend().write_buffer(src, 0, &payload).unwrap();
    let gpu_rounds = || {
        dev.submit_with(|list| {
            list.copy_buffer(dst, 0, src, 0, size as u64)?;
            list.barrier(dxd_core::Barrier::All);
            Ok(())
        })
        .unwrap()
    };
    gpu_rounds();
    gpu_rounds(); // warm the session pool
    const ROUNDS: usize = 10;
    let t0 = Instant::now();
    for _ in 0..ROUNDS {
        gpu_rounds();
    }
    let gpu = t0.elapsed();
    println!(
        "GPU  4 MiB: {:.2} ms/round ({:.0} MB/s, gpu_copies={})",
        gpu.as_secs_f64() * 1e3 / ROUNDS as f64,
        (size * ROUNDS) as f64 / gpu.as_secs_f64() / 1e6,
        agx.gpu_copy_count()
    );

    // Host part: the product default (host memcpy). Same size as the GPU
    // part for a clean comparison — the flag (not size eligibility) picks
    // the path now.
    agx.set_gpu_copy_first(false);
    let hsrc = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
    let hdst = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
    let hpayload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    dev.backend().write_buffer(hsrc, 0, &hpayload).unwrap();
    let t0 = Instant::now();
    for _ in 0..ROUNDS {
        dev.submit_with(|list| {
            list.copy_buffer(hdst, 0, hsrc, 0, size as u64)?;
            list.barrier(dxd_core::Barrier::All);
            Ok(())
        })
        .unwrap();
    }
    let host = t0.elapsed();
    println!(
        "HOST 4 MiB: {:.2} ms/round ({:.0} MB/s)  [product default]",
        host.as_secs_f64() * 1e3 / ROUNDS as f64,
        (size * ROUNDS) as f64 / host.as_secs_f64() / 1e6,
    );

    // Correctness of both paths (the GPU one verified bit-exact elsewhere).
    let mut out = vec![0u8; size];
    dev.backend().read_buffer(hdst, 0, &mut out).unwrap();
    assert_eq!(out, hpayload, "host copy mismatch");
    let mut out2 = vec![0u8; size];
    dev.backend().read_buffer(dst, 0, &mut out2).unwrap();
    assert_eq!(out2, payload, "gpu copy mismatch");
    println!("both paths bit-exact");
}
