#![cfg(target_os = "macos")]
// The copy-path bottleneck measurement: serial vs pipelined dispatch.
//
// The v3 copy path runs ~1.1-1.6 ms per 64 KiB dispatch (~59 MB/s). Where
// does the time go — the submit ioctl, the GPU job, or the poll loop's
// detection latency? This probe measures both regimes with the copy
// kernel (idempotent same-pattern chunks, so pipelined jobs are
// independent and the final state is correct if all complete):
//
//   serial:    N x (dispatch + poll-until-match)   — the current flow
//   pipelined: N x dispatch (no poll) + one poll   — submit rate + queue
//              depth tolerance in one number
//
// Run: cargo run -p dxd-agx --example native_copy_pipeline
use dxd_agx::native::{shader_copy_patches, DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

const CHUNK: usize = 16384 * 4; // 64 KiB = 16384 threads (copy v3 chunk)

fn main() {
    let mut session = NativeSession::setup(false).expect("setup");

    // A deterministic pattern (LCG bytes — the copy kernel is bit-exact).
    let mut state = 0xABCDEF01u32;
    let mut pattern = Vec::with_capacity(CHUNK);
    while pattern.len() < CHUNK {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        pattern.extend_from_slice(&state.to_le_bytes());
    }
    pattern.truncate(CHUNK);

    let dispatch = |session: &mut NativeSession| {
        session
            .dispatch(&DispatchOptions {
                region_raw_writes: vec![(0, pattern.clone())],
                bind_slots: vec![
                    (0, NativeSession::REGION_RID),
                    (1, NativeSession::REGION_RID + CHUNK as u32),
                ],
                shader_patches: shader_copy_patches(),
                cdm_patches: vec![(0x10, (CHUNK / 4) as u32)],
                ..Default::default()
            })
            .expect("dispatch")
    };
    let poll = |session: &mut NativeSession| -> bool {
        let deadline = Instant::now() + Duration::from_millis(1000);
        loop {
            if let Ok(s) = session.region_read(CHUNK, CHUNK) {
                if s == pattern {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    // Phase 0: the hot path's staging write — region20_write(64 KiB) into
    // the kext mapping. If this is slow (uncached/write-combined memory),
    // it dominates the per-chunk cost regardless of the poll design.
    {
        let chunk = 64 * 1024;
        let buf = vec![0xA5u8; chunk];
        let t0 = Instant::now();
        const WRITES: usize = 100;
        for _ in 0..WRITES {
            session.region20_write(0, &buf).expect("region20 write");
        }
        let dt = t0.elapsed();
        println!(
            "phase 0: region20_write 64 KiB x {WRITES}: {:.1} us/write ({:.1} GB/s)",
            dt.as_secs_f64() * 1e6 / WRITES as f64,
            (chunk * WRITES) as f64 / dt.as_secs_f64() / 1e9,
        );
    }

    // Phase 1: serial dispatch+poll baseline (the honest single-session
    // number). The old "pipelined" variant here was FLAKY BY DESIGN —
    // one session + region #2's per-dispatch reset means a queued job
    // can read region_base garbage 'a' if it executes inside the next
    // dispatch's reset window (observed: N=10 drain timeouts). Real
    // pipelining is session-isolated (the backend, phase 2) and race-
    // free (native_copy_race); a single session can never pipeline.
    for n in [10usize, 30] {
        dispatch(&mut session);
        poll(&mut session);
        let t0 = Instant::now();
        let mut ok = true;
        for _ in 0..n {
            dispatch(&mut session);
            ok &= poll(&mut session);
        }
        let serial = t0.elapsed();
        let mb = (n * CHUNK) as f64 / 1e6;
        println!(
            "N={n:>2}: serial {:>7.1} ms ({:>5.1} MB/s, ok={})",
            serial.as_secs_f64() * 1e3,
            mb / serial.as_secs_f64(),
            ok,
        );
    }

    // Phase 2: end-to-end through the AgxBackend (the session-pooled
    // pipeline, v4.1). Cold = pool setup (4 sessions) included; warm =
    // steady state.
    {
        use dxd_core::{Backend, BufferDesc, BufferUsage, Device};
        use std::sync::Arc;
        let agx = Arc::new(dxd_agx::AgxBackend::new().expect("agx backend"));
        let dev = Device::new(agx.clone()).expect("device");
        let usage = BufferUsage::host();
        let size = 4 * 1024 * 1024usize;
        let src = dev
            .create_buffer(BufferDesc::new(size as u64, usage).unwrap())
            .unwrap();
        let dst = dev
            .create_buffer(BufferDesc::new(size as u64, usage).unwrap())
            .unwrap();
        let mut state = 0x13579BDFu32;
        let mut payload = Vec::with_capacity(size);
        while payload.len() < size {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.extend_from_slice(&state.to_le_bytes());
        }
        payload.truncate(size);
        dev.backend().write_buffer(src, 0, &payload).unwrap();

        let mut prev = agx.copy_timing();
        let mut dispatch_prev = agx.dispatch_timing();
        for round in 0..2 {
            let t0 = Instant::now();
            dev.submit_with(|list| {
                list.copy_buffer(dst, 0, src, 0, size as u64)?;
                list.barrier(dxd_core::Barrier::All);
                Ok(())
            })
            .unwrap();
            let mut out = vec![0u8; size];
            dev.backend().read_buffer(dst, 0, &mut out).unwrap();
            let dt = t0.elapsed();
            let ok = out == payload;
            let cur = agx.copy_timing();
            let dc = (cur.3 - prev.3).max(1) as f64;
            println!(
                "backend 4 MiB copy [{}]: {:.1} ms ({:.0} MB/s, bit-exact={})",
                if round == 0 { "cold" } else { "warm" },
                dt.as_secs_f64() * 1e3,
                (size as f64 / 1e6) / dt.as_secs_f64(),
                ok,
            );
            println!(
                "    phase ns/chunk ({} chunks): guard={:.0} stage={:.0} dispatch={:.0} | sum={:.0}",
                cur.3 - prev.3,
                (cur.0 - prev.0) as f64 / dc,
                (cur.1 - prev.1) as f64 / dc,
                (cur.2 - prev.2) as f64 / dc,
                ((cur.0 - prev.0) + (cur.1 - prev.1) + (cur.2 - prev.2)) as f64 / dc,
            );
            let dd = agx.dispatch_timing();
            let dd_prev = dispatch_prev;
            dispatch_prev = dd;
            let dcnt = (dd.3 - dd_prev.3).max(1) as f64;
            println!(
                "    dispatch anatomy ns/call ({} calls): drain={:.0} apply={:.0} submit={:.0}",
                dd.3 - dd_prev.3,
                (dd.0 - dd_prev.0) as f64 / dcnt,
                (dd.1 - dd_prev.1) as f64 / dcnt,
                (dd.2 - dd_prev.2) as f64 / dcnt,
            );
            assert!(ok, "backend copy mismatch");
            prev = cur;
        }
        println!("gpu_copy_count = {}", agx.gpu_copy_count());
    }
}
