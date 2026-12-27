//! Pure-Rust native AGX replay test (macOS, Apple Silicon only).
//!
//! Executes the captured add-compute (out[i] = a[i] + b[i], grid 4) through
//! dxdirect's own IOKit path with zero Metal — the Rust port of the C
//! native_replay.c that passed 5/5. Expected GPU output: 11, 22, 33, 44.

#![cfg(all(target_os = "macos", not(dxd_ci)))]

use std::time::Duration;

#[test]
fn agx_native_replay_add_compute() {
    let report = dxd_agx::native::replay_add(Duration::from_secs(10))
        .expect("native replay ran to completion");

    assert!(
        report.passed,
        "GPU output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
    assert_eq!(report.calls, 34, "all captured calls replayed");
    assert!(report.mem_writes >= 15, "resource contents restored");

    // The add kernel's signature output: 11.0f 22.0f 33.0f 44.0f.
    let floats: Vec<f32> = report
        .actual
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    assert_eq!(floats, vec![11.0, 22.0, 33.0, 44.0]);
}

fn f32_bytes(vals: &[f32; 4]) -> Vec<u8> {
    vals.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// Region #20 (the captured second region, rid 0x58000, empty 128 KiB) is
/// replay-era — in the binding domain. Redirecting slot 1 (b) at
/// 0x58000+0x1000 with staged data should make the kernel read it, giving
/// the backend a second scratch region (256 KiB total). Safe experiment:
/// an unresolvable in-family rid reads zeros (no fault — proven with the
/// late-rid probes).
#[test]
fn agx_native_region20_bindable() {
    let mut session =
        dxd_agx::native::NativeSession::setup(false).expect("session setup");
    assert_ne!(session.region20_live(), 0, "region20 live VA learned");
    assert!(
        session.region20_size() >= 0x20000,
        "region20 size = {:#x}",
        session.region20_size()
    );
    assert_eq!(session.region20_rid(), dxd_agx::native::REGION20_RID);

    // Stage the pattern at region20 + 0x1000.
    let pattern = f32_bytes(&[100.0, 200.0, 300.0, 400.0]);
    session.region20_write(0x1000, &pattern).unwrap();
    let back = session.region20_read(0x1000, 16).unwrap();
    assert_eq!(back, pattern, "region20 CPU write/readback");

    // Redirect slot 1 (b) at region20+0x1000 and dispatch: out = a + b.
    session
        .dispatch(&dxd_agx::native::DispatchOptions {
            bind_slots: vec![(1, dxd_agx::native::REGION20_RID + 0x1000)],
            ..Default::default()
        })
        .expect("dispatch");
    assert!(
        session
            .poll_output(&f32_bytes(&[101.0, 202.0, 303.0, 404.0]), Duration::from_secs(5))
            .unwrap(),
        "GPU did not read region20 via the redirected binding"
    );
}

/// Stage 1 of the mid-replay insertion experiment: insert a region clone
/// after the a/b/out children (step 8) and verify (a) the kext reports a
/// fresh rid/VA/size, (b) the inserted region is CPU-writable, and (c) the
/// baseline add still produces {11,22,33,44}.
///
/// IGNORED — the experiment ran and (c) FAILED: streams #22/#23 are NOT
/// inert (their contents reference rids 0x31c00/0x31d00/0x5c000/0x80000 —
/// argument buffers, region #20, and each other), so an insertion shifts
/// rids out from under them and the replay breaks. Fresh-resource
/// bindability therefore requires a full self-authored setup sequence
/// (relayed references included) — see NOTES. Kept as the documented
/// repro; run with --ignored only when intentionally probing.
#[test]
#[ignore = "negative result: streams #22/#23 reference rids; insertion breaks the replay (see NOTES)"]
fn agx_native_insert_region_stage1() {
    let insertions = [dxd_agx::native::InsertRegion {
        after_step: 8,
        clone_call: 2,
        patches: Vec::new(),
    }];
    let mut session =
        dxd_agx::native::NativeSession::setup_with_insertions(false, &[], &insertions)
            .expect("setup with insertion");
    let irs = session.inserted_regions();
    assert_eq!(irs.len(), 1, "one inserted region");
    let ir = &irs[0];
    assert_ne!(ir.rid, 0, "inserted rid");
    assert_ne!(ir.va, 0, "inserted VA");
    assert!(ir.size >= 0x20000, "inserted size = {:#x}", ir.size);

    let payload: Vec<u8> = (0..64u32).map(|i| (i % 251) as u8).collect();
    session.inserted_write(0, 0x100, &payload).unwrap();
    let back = session.inserted_read(0, 0x100, 64).unwrap();
    assert_eq!(back, payload, "inserted region CPU write/readback");

    session.dispatch(&Default::default()).expect("dispatch");
    let expected: Vec<u8> = [11.0f32, 22.0, 33.0, 44.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    assert!(
        session
            .poll_output(&expected, Duration::from_secs(5))
            .unwrap(),
        "baseline add broken by the insertion"
    );
}

/// Persistent session: ONE connection, MANY dispatches, each fully reset
/// (no state leaks): add -> copy (b=0) -> threads=2 -> add again. This is
/// the backend's per-frame submit shape.
#[test]
fn agx_native_session_multi_dispatch() {
    let mut session =
        dxd_agx::native::NativeSession::setup(false).expect("session setup");
    let t = Duration::from_secs(10);

    // 1: baseline add -> {11,22,33,44}
    session
        .dispatch(&Default::default())
        .expect("dispatch 1");
    assert!(
        session
            .poll_output(&f32_bytes(&[11.0, 22.0, 33.0, 44.0]), t)
            .unwrap(),
        "dispatch 1 (add) did not produce 11/22/33/44"
    );

    // 2: copy mode (b=0) -> {1,2,3,4}
    session
        .dispatch(&dxd_agx::native::DispatchOptions {
            region_b: Some([0.0, 0.0, 0.0, 0.0]),
            ..Default::default()
        })
        .expect("dispatch 2");
    assert!(
        session
            .poll_output(&f32_bytes(&[1.0, 2.0, 3.0, 4.0]), t)
            .unwrap(),
        "dispatch 2 (copy) did not produce 1/2/3/4"
    );

    // 3: threads=2 -> {11,22,0,0} (baseline reset zeroes out[2..4])
    session
        .dispatch(&dxd_agx::native::DispatchOptions {
            cdm_patches: vec![(0x10, 2)],
            ..Default::default()
        })
        .expect("dispatch 3");
    assert!(
        session
            .poll_output(&f32_bytes(&[11.0, 22.0, 0.0, 0.0]), t)
            .unwrap(),
        "dispatch 3 (threads=2) did not produce 11/22/0/0"
    );

    // 4: add again — dispatch-3 patches must NOT leak -> {11,22,33,44}
    session
        .dispatch(&Default::default())
        .expect("dispatch 4");
    assert!(
        session
            .poll_output(&f32_bytes(&[11.0, 22.0, 33.0, 44.0]), t)
            .unwrap(),
        "dispatch 4 (add, patches reset) did not produce 11/22/33/44"
    );

    let (calls, mem_writes) = session.setup_stats();
    assert_eq!(calls, 34);
    assert!(mem_writes >= 15);
}

/// dxdirect-owned input data: our own floats flow through the GPU (the C
/// probe's AGX_NATIVE_OWN_A mechanism, proven {100..400} -> {110..440}).
#[test]
fn agx_native_replay_own_data() {
    let options = dxd_agx::native::ReplayOptions {
        own_a: Some([100.0, 200.0, 300.0, 400.0]),
        ..Default::default()
    };
    let report = dxd_agx::native::replay_add_with(&options, Duration::from_secs(10))
        .expect("native replay ran to completion");
    assert!(
        report.passed,
        "own-data output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
    let floats: Vec<f32> = report
        .actual
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    assert_eq!(floats, vec![110.0, 220.0, 330.0, 440.0]);
}

/// The rid = resource_rid + byte_offset model: the region's own rid is
/// 0x30000 (creation #2's OUT+0 handle) and its slots sit at +0/+0x100/
/// +0x200, so binding slot 1 (normally rid 0x30100 = region+0x100)
/// redirected to 0x31000 should make the kernel read `b` from region+
/// 0x1000. If the GPU output becomes a + values_at_0x1000, arbitrary
/// offsets inside the region are bindable — the backend's 128 KiB GPU
/// scratchpad design.
#[test]
fn agx_native_replay_binding_offset() {
    let b_vals = [100.0f32, 200.0, 300.0, 400.0];
    let options = dxd_agx::native::ReplayOptions {
        region_writes: vec![(0x1000, b_vals)],
        bind_slots: vec![(1, 0x31000)],
        // a = captured {1,2,3,4}; out = a + b@region+0x1000
        expected_override: Some(f32_bytes(&[101.0, 202.0, 303.0, 404.0])),
        ..Default::default()
    };
    let report = dxd_agx::native::replay_add_with(&options, Duration::from_secs(10))
        .expect("native replay ran to completion");
    assert!(
        report.passed,
        "binding-offset output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
}

/// GPU COPY mode: b = 0 turns the add kernel into out = a + 0 = a — the
/// data-movement primitive the AGX backend needs, exercised entirely on
/// GPU with dxdirect-chosen bytes.
#[test]
fn agx_native_replay_gpu_copy_mode() {
    let options = dxd_agx::native::ReplayOptions {
        own_a: Some([7.0, 8.0, 9.0, 10.0]),
        region_b: Some([0.0, 0.0, 0.0, 0.0]),
        ..Default::default()
    };
    let report = dxd_agx::native::replay_add_with(&options, Duration::from_secs(10))
        .expect("native replay ran to completion");
    assert!(
        report.passed,
        "copy-mode output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
    let floats: Vec<f32> = report
        .actual
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    assert_eq!(floats, vec![7.0, 8.0, 9.0, 10.0]);
}

/// dxdirect-authored SHADER CODE: one byte at shader-library offset 0x6e0
/// turns the captured add kernel into a multiply kernel (0xe5 fadd -> 0xed
/// fmul, located by diffing m6_add.cap against m6_mul.cap — the only byte
/// that differs in the whole 64 KiB library). If the GPU output becomes
/// {10, 40, 90, 160} the kernel semantics are dxdirect-controlled.
#[test]
fn agx_native_replay_shader_opcode_patch() {
    let options = dxd_agx::native::ReplayOptions {
        shader_patches: vec![(
            dxd_agx::native::SHADER_ARITH_OFFSET,
            dxd_agx::native::SHADER_OPCODE_FMUL,
        )],
        expected_override: Some(f32_bytes(&[10.0, 40.0, 90.0, 160.0])),
        ..Default::default()
    };
    let report = dxd_agx::native::replay_add_with(&options, Duration::from_secs(10))
        .expect("native replay ran to completion");
    assert!(
        report.passed,
        "shader-patch output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
}

/// dxdirect-authored launch words: CDM +0x10 = total-threads X. With X=2
/// only the first two outputs are written (the C probe proved this linear).
#[test]
fn agx_native_replay_thread_control() {
    let options = dxd_agx::native::ReplayOptions {
        cdm_patches: vec![(0x10, 2)],
        expected_override: Some(f32_bytes(&[11.0, 22.0, 0.0, 0.0])),
        ..Default::default()
    };
    let report = dxd_agx::native::replay_add_with(&options, Duration::from_secs(10))
        .expect("native replay ran to completion");
    assert!(
        report.passed,
        "thread-control output mismatch — expected {:?}, got {:?}",
        report.expected, report.actual
    );
}