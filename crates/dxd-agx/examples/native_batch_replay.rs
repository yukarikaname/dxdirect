#![cfg(target_os = "macos")]
// The batching lever's proof + first measured dxdirect number.
//
// m6_batch.cap is Metal submitting SIXTY-FOUR compute dispatches in ONE
// command buffer (one CapTrap, stream of 64 x 192-byte command blocks,
// expected output 1024 B = 64 x 16 B). This replays that capture through
// dxdirect's own native path (BatchSession) and asks the two questions
// that decide the dispatch-bound performance target:
//
//   1. Does ONE trap0 submit execute all 64 dispatches? (bit-exact 1024 B
//      readback after zeroing the output window)
//   2. What does the submit cost — and what is it per dispatch?
//      (Metal's batched baseline: 1.83 us/dispatch; dxdirect's
//      single-dispatch trap0: ~17 us. At N=64 the amortized cost target
//      is ~0.27 us/dispatch IF the trap0 cost stays flat.)
//
// Run: cargo run -p dxd-agx --release --example native_batch_replay
use dxd_agx::native_batch::BatchSession;
use std::time::{Duration, Instant};

fn main() {
    let trace = std::env::args().any(|a| a == "--trace");
    let iters: usize = std::env::args()
        .position(|a| a == "--iters")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(200);

    let authored = std::env::args().any(|a| a == "--authored");
    eprintln!(
        "== BatchSession setup (m6_batch {})==",
        if authored { "dxdirect-AUTHORED" } else { "replay" }
    );
    let t0 = Instant::now();
    let mut session = BatchSession::setup(trace).expect("batch setup");
    let setup = t0.elapsed();
    let (calls, mems) = session.setup_stats();
    println!(
        "setup: {calls} calls, {mems} resource images restored, queue={}, took {:.1} ms",
        session.queue_id(),
        setup.as_secs_f64() * 1e3
    );

    // --authored: overwrite the restored stream with the runtime-built
    // dxdirect stream (batch_stream::author_stream(64)) before any submit,
    // so the measured numbers are for dxdirect's OWN authored workload.
    if authored {
        session.write_authored_stream(64).expect("author stream");
        println!("mode: dxdirect-AUTHORED stream (write_authored_stream(64), built at runtime)");
    }

    let expected = session.expected();
    println!(
        "expected output: {} bytes (batch size = {} x 16 B)",
        expected.len(),
        expected.len() / 16
    );

    // Optional pipelined sustained-throughput mode: submit K batches
    // back-to-back (no waiting), then measure wall time to quiescence.
    // All batches write IDENTICAL bytes to the same output window
    // (deterministic replay), so in-flight racing is benign and the
    // final verify is still meaningful.
    if let Some(pos) = std::env::args().position(|a| a == "--pipeline") {
        let k: usize = std::env::args()
            .nth(pos + 1)
            .and_then(|n| n.parse().ok())
            .unwrap_or(1000);
        let per = expected.len() / 16;
        // Zero the window first: a match afterwards proves FRESH GPU
        // writes across the whole pipelined run.
        session.zero_output(expected.len()).expect("zero_output");
        let mut submit_sum: u128 = 0;
        let mut submit_max: u64 = 0;
        let t0 = Instant::now();
        for _ in 0..k {
            let ns = session.submit().expect("pipeline submit");
            submit_max = submit_max.max(ns);
            submit_sum += ns as u128;
        }
        // With the kext applying backpressure at depth (measured: submit
        // cost roughly doubles vs isolated), the submit-phase wall IS the
        // sustained rate — GPU consumption and CPU submits run in
        // lockstep. The tail (<=1 in-flight batch) lands during verify.
        let submit_wall = t0.elapsed();
        let drained = session.drain_notifications();
        let ok = session.verify(Duration::from_secs(10)).expect("verify");
        let total_wall = t0.elapsed();
        println!("\n== pipelined: {k} batches ({} dispatches) ==", k * per);
        println!(
            "submit: avg {:.2} us/batch, max {:.2} us (isolated floor ~17), wall {:.1} ms",
            submit_sum as f64 / k as f64 / 1e3,
            submit_max as f64 / 1e3,
            submit_wall.as_secs_f64() * 1e3
        );
        println!(
            "sustained (backpressured submits, GPU-inclusive): {:.3} us/dispatch = {} dispatches/s",
            submit_wall.as_nanos() as f64 / (k * per) as f64 / 1e3,
            (k * per) as f64 / submit_wall.as_secs_f64()
        );
        println!(
            "tail+verify: total wall {:.1} ms; notifications drained: {drained}; output bit-exact after zeroing: {ok}",
            total_wall.as_secs_f64() * 1e3
        );
        if !ok {
            std::process::exit(1);
        }
        return;
    }

    // --- Proof 1: one submit, bit-exact 64-dispatch output -------------
    let submit_ns = session.submit().expect("submit #1");
    let t_wait = Instant::now();
    let ok = session.verify(Duration::from_secs(5)).expect("verify");
    let wait = t_wait.elapsed();
    println!(
        "submit #1: trap0 accepted in {:.2} us; output bit-exact: {ok} (wait {:.2} us)",
        submit_ns as f64 / 1e3,
        wait.as_secs_f64() * 1e6
    );
    if !ok {
        let drained = session.drain_notifications();
        println!("FAIL: output did not match ({drained} notifications drained)");
        std::process::exit(1);
    }

    // --- Proof 2 + measurement: re-submit with a zeroed output window --
    // Zeroing proves each poll match is a FRESH GPU write, not stale data.
    let mut submit_ns_sum: u128 = 0;
    let mut complete_ns_sum: u128 = 0;
    let mut fails = 0usize;
    let n = session.expected_len();
    for i in 0..iters {
        session.zero_output(n).expect("zero_output");
        let ns = session.submit().expect("submit");
        let t = Instant::now();
        let ok = session.verify(Duration::from_secs(2)).expect("verify");
        let done = t.elapsed().as_nanos() as u128;
        if !ok {
            fails += 1;
            if fails <= 3 {
                println!("iter {i}: MISMATCH after zeroing");
            }
            continue;
        }
        submit_ns_sum += ns as u128;
        complete_ns_sum += done;
    }

    let per = expected.len() / 16; // dispatches per batch (16 B each)
    let avg_submit = submit_ns_sum as f64 / iters as f64 / 1e3; // us
    let avg_done = complete_ns_sum as f64 / iters as f64 / 1e3; // us
    println!(
        "\n== {iters} re-submits (zeroed output each time), {fails} mismatches =="
    );
    println!("trap0 submit:      {avg_submit:>8.2} us/batch");
    println!(
        "submit->done:      {avg_done:>8.2} us/batch  (GPU completion latency)"
    );
    println!("per dispatch:      {:>8.4} us  (submit amortized over {per})", avg_submit / per as f64);
    println!("\nReference points (metal_baseline.m, same machine, 2026-12-27):");
    println!("  Metal encode+commit CPU floor:   11.24 us/dispatch (metric 2c)");
    println!("  Metal batched end-to-end rate:    1.65 us/dispatch (metric 2b, GPU-incl)");
    println!("  dxdirect single-dispatch trap0:  ~17 us/dispatch");
    let cpu_beat = (11.24 - avg_submit / per as f64) / 11.24 * 100.0;
    let e2e_beat = (1.65 - avg_submit / per as f64) / 1.65 * 100.0;
    println!(
        "  dxdirect batched CPU: {} us/dispatch -> {:.0}% below Metal's CPU floor, {:.0}% below Metal's batched end-to-end rate",
        avg_submit / per as f64, cpu_beat, e2e_beat
    );
}