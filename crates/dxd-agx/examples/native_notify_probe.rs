#![cfg(target_os = "macos")]
// Per-job completion-notification semantics probe.
//
// The kext posts (start_ns, end_ns, status) records to each connection's
// notification ring (IODataQueue, created by the 0x10 setup call). If
// exactly ONE record arrives per dispatch and arrival implies GPU
// completion, the copy pipeline's content-poll guard (12.8 us/chunk)
// becomes a ring check (~0.5 us) + one materialization pass — and the
// notify arrival times across sessions measure the kext's real drain
// parallelism (the ~30 us/job aggregate floor's true source).
//
// Run: cargo run -p dxd-agx --release --example native_notify_probe
use dxd_agx::native::{shader_copy_patches, DispatchOptions, NativeSession};
use std::time::{Duration, Instant};

fn dispatch_job(session: &mut NativeSession, payload: &[u8]) {
    let r20 = session.region20_rid();
    let threads = (payload.len() / 4) as u32;
    session
        .dispatch(&DispatchOptions {
            region_raw_writes: vec![(0, payload.to_vec())],
            bind_slots: vec![(0, NativeSession::REGION_RID), (1, r20)],
            shader_patches: shader_copy_patches(),
            cdm_patches: vec![(0x10, threads)],
            skip_restore: true,
            ..Default::default()
        })
        .expect("dispatch");
}

fn wait_notify(
    session: &mut NativeSession,
    timeout: Duration,
) -> Option<(Duration, Vec<(u64, u64, u64)>)> {
    let t0 = Instant::now();
    loop {
        if session.notifications_pending() {
            let recs = session.drain_notifications_verbose();
            return Some((t0.elapsed(), recs));
        }
        if t0.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_micros(20));
    }
}

fn main() {
    let chunk = 16384 * 4; // 64 KiB
    let mut state = 0x1234_5678u32;
    let mut payload = Vec::with_capacity(chunk);
    while payload.len() < chunk {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        payload.extend_from_slice(&state.to_le_bytes());
    }
    payload.truncate(chunk);

    // 1. baseline: what does setup leave in the ring?
    let mut session = NativeSession::setup(false).expect("setup");
    let pre = session.drain_notifications();
    println!("1. setup baseline notifications: {pre}");

    // 2. single dispatch: exactly one record? timing? status? content?
    dispatch_job(&mut session, &payload);
    match wait_notify(&mut session, Duration::from_secs(2)) {
        Some((dt, recs)) => {
            println!(
                "2. single job: notify in {:.1} us, {} record(s)",
                dt.as_secs_f64() * 1e6,
                recs.len()
            );
            for (s, e, st) in &recs {
                println!(
                    "   start={s} end={e} dur={:.1} us status={st}",
                    (*e).saturating_sub(*s) as f64 / 1000.0
                );
            }
        }
        None => println!("2. single job: NO notification within 2s"),
    }
    // does a SECOND record (completion phase?) arrive later?
    std::thread::sleep(Duration::from_millis(200));
    let late = session.drain_notifications();
    let got = session.region20_read(0, chunk).expect("read");
    println!(
        "   after 200ms: {late} late record(s), content exact: {}",
        got == payload
    );

    // 3. full timeline: every record's arrival + when the content lands.
    //    A DIFFERENT payload: region20 already holds `payload` from step 2,
    //    so only new bytes prove this job wrote.
    let payload2: Vec<u8> = payload.iter().map(|b| b ^ 0xA5).collect();
    dispatch_job(&mut session, &payload2);
    let t0 = Instant::now();
    let mut events: Vec<String> = Vec::new();
    let mut content_at: Option<Duration> = None;
    let mut quiet_since = t0.elapsed();
    loop {
        if content_at.is_none() {
            if let Ok(g) = session.region20_read(0, chunk) {
                if g == payload2 {
                    content_at = Some(t0.elapsed());
                    events.push(format!("CONTENT at {:.1} us", content_at.unwrap().as_secs_f64() * 1e6));
                }
            }
        }
        if session.notifications_pending() {
            let recs = session.drain_notifications_verbose();
            for (s, e, st) in &recs {
                events.push(format!(
                    "REC at {:.1} us (dur={:.1} us status={st})",
                    t0.elapsed().as_secs_f64() * 1e6,
                    (*e).saturating_sub(*s) as f64 / 1000.0
                ));
            }
            quiet_since = t0.elapsed();
        }
        let done = content_at.is_some() && t0.elapsed() - quiet_since > Duration::from_millis(100);
        if done || t0.elapsed() > Duration::from_secs(3) {
            break;
        }
        std::thread::sleep(Duration::from_micros(50));
    }
    println!("3. timeline: {}", events.join(" | "));

    // 4. multi-session parallelism: 4 sessions, one job each; the spread
    //    of notify arrivals measures the kext's drain parallelism.
    let mut sessions: Vec<NativeSession> = (0..4)
        .map(|_| NativeSession::setup(false).expect("setup"))
        .collect();
    for s in sessions.iter_mut() {
        s.drain_notifications();
    }
    let t0 = Instant::now();
    for s in sessions.iter_mut() {
        dispatch_job(s, &payload);
    }
    let submit_all = t0.elapsed();
    let mut arrivals = Vec::new();
    for s in sessions.iter_mut() {
        match wait_notify(s, Duration::from_secs(2)) {
            Some((dt, recs)) => arrivals.push((dt, recs.len())),
            None => arrivals.push((Duration::from_secs(2), 0)),
        }
    }
    println!(
        "4. 4 sessions: submits {:.0} us total; notify arrivals: {}",
        submit_all.as_secs_f64() * 1e6,
        arrivals
            .iter()
            .map(|(d, n)| format!("{:.0}us/{}rec", d.as_secs_f64() * 1e6, n))
            .collect::<Vec<_>>()
            .join(", ")
    );

    // 5. sequential per-session accounting: 8 jobs, one record each?
    let mut ok = true;
    for k in 0..8u32 {
        dispatch_job(&mut sessions[0], &payload);
        match wait_notify(&mut sessions[0], Duration::from_secs(2)) {
            Some((_, recs)) => {
                if recs.len() != 1 || recs.iter().any(|r| r.2 != 0) {
                    ok = false;
                    println!(
                        "5. job {k}: {} rec(s), statuses {:?}",
                        recs.len(),
                        recs.iter().map(|r| r.2).collect::<Vec<_>>()
                    );
                }
            }
            None => {
                ok = false;
                println!("5. job {k}: no notification");
            }
        }
    }
    println!(
        "5. 8 sequential jobs: exactly-one-record + status-0: {ok} (drained {})",
        sessions[0].notifications_drained()
    );

    // 6. THE parallelism measurement: 8 sessions, one job each (small
    //    4 KiB chunks so the poll round is cheap), tight round-robin
    //    content polling — per-job completion times show whether the
    //    kext drains queues in parallel or serially.
    let small = 1024 * 4;
    let spayload: Vec<u8> = payload[..small].iter().map(|b| b ^ 0x5A).collect();
    let mut s8: Vec<NativeSession> = (0..8)
        .map(|_| NativeSession::setup(false).expect("setup"))
        .collect();
    for s in s8.iter_mut() {
        s.drain_notifications();
    }
    let t0 = Instant::now();
    for s in s8.iter_mut() {
        dispatch_job(s, &spayload);
    }
    let submit_all = t0.elapsed();
    let mut done_at = vec![None; 8];
    let mut remaining = 8usize;
    loop {
        for (k, s) in s8.iter_mut().enumerate() {
            if done_at[k].is_some() {
                continue;
            }
            if let Ok(g) = s.region20_read(0, small) {
                if g == spayload {
                    done_at[k] = Some(t0.elapsed());
                    remaining -= 1;
                }
            }
        }
        if remaining == 0 || t0.elapsed() > Duration::from_secs(2) {
            break;
        }
    }
    let total = t0.elapsed();
    println!(
        "6. 8-session parallel: submits {:.0} us; completions: {} us; all-done {:.0} us ({:.1} us/job amortized)",
        submit_all.as_secs_f64() * 1e6,
        done_at
            .iter()
            .enumerate()
            .map(|(k, d)| format!(
                "#{k}:{:.0}",
                d.map(|d| d.as_secs_f64() * 1e6).unwrap_or(f64::NAN)
            ))
            .collect::<Vec<_>>()
            .join(" "),
        total.as_secs_f64() * 1e6,
        total.as_secs_f64() * 1e6 / 8.0
    );
}

