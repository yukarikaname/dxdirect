//! Batch replay proof: the m6_batch capture — Metal's 64-dispatch command
//! buffer — replayed through dxdirect's OWN native path, one trap0 submit
//! executing all 64 dispatches.
//!
//! [`BatchSession::setup`] replays the captured m6_batch call sequence and
//! resource contents (the multi-dispatch stream with its N x 192-byte
//! command blocks, the CDM, the binding table, the shader library) onto a
//! fresh IOKit connection with the same VA learning NativeSession does for
//! m6_add. [`BatchSession::submit`] then issues ONE IOConnectTrap4 — the
//! captured fast-path submit — and [`BatchSession::verify`] polls the
//! captured expected output (1024 B = 64 x 16 B) bit-exact.
//!
//! This is the batching lever's proof vehicle (NOTES, "BATCHING DECODED"):
//! if one trap0 reproduces all 64 outputs, dxdirect's per-dispatch cost is
//! trap0_time / N instead of the ~17 us single-dispatch floor.
//!
//! Teardown calls in the capture (sel 0x11/0x08 after the expected-output
//! mem op) are dropped at generation time (--drop-sel) — replaying them
//! would destroy the session before submit.

use crate::native::{patch, NativeError, Result, VaMap};
use crate::native_ops_batch::{
    NativeMem, NativeStep, NATIVE_CALLS, NATIVE_MEMS, NATIVE_STEPS, NATIVE_TRAP,
};
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// Struct-out buffers are capped at 128 bytes (same as NativeSession).
const SOUT_MAX: usize = 128;

/// A replayed m6_batch session: setup once, submit the batched trap0 many
/// times, verify the 64-dispatch output each time.
pub struct BatchSession {
    conn: crate::ffi::MachPort,
    service: crate::ffi::IoObject,
    queue_id: u64,
    trace: bool,
    map: VaMap,
    /// Live CPU address of the expected-output resource (kind-3 mem op).
    expected_target: u64,
    /// Live notification queue (0x10) + our port — without the port the
    /// kext stalls the job pipeline after ~24 completions (NativeSession
    /// mechanism, same requirement here).
    notif_live: u64,
    notif_id: u32,
    notif_port: crate::ffi::MachPort,
    /// Live rid per creation call (index = NATIVE_CALLS position; 0 when
    /// not a creation) — the batch stream's binding references key off
    /// these; kept for the per-dispatch parameter RE.
    live_rids: Vec<u32>,
    /// (captured VA, live VA, length) of every restored kind-1 mem op.
    mem_targets: Vec<(u64, u64, usize)>,
    setup_calls: usize,
    setup_mem_writes: usize,
    submits: std::sync::atomic::AtomicU64,
}

impl BatchSession {
    /// Open a fresh connection and replay the captured m6_batch setup. The
    /// Trap step is skipped — submits happen in [`submit`](Self::submit).
    pub fn setup(trace: bool) -> Result<Self> {
        let opened = match crate::open_g18g_capture_agx(crate::AGX_SERVICE_TYPE) {
            Ok(opened) => opened,
            Err(crate::OpenAgxError::NoService) => return Err(NativeError::ServiceNotFound),
            Err(crate::OpenAgxError::UnsupportedChip(name)) => {
                return Err(NativeError::UnsupportedChip(name));
            }
        };
        let (service, conn) = (opened.service, opened.conn);

        match Self::setup_on(conn, trace) {
            Ok(mut session) => {
                session.service = service;
                Ok(session)
            }
            Err(e) => {
                // SAFETY: conn is a live connection owned by this scope.
                unsafe {
                    crate::ffi::IOServiceClose(conn);
                    crate::ffi::IOObjectRelease(service);
                }
                Err(e)
            }
        }
    }

    fn setup_on(conn: crate::ffi::MachPort, trace: bool) -> Result<Self> {
        let mut map = VaMap::default();
        let mut session = Self {
            conn,
            service: 0,
            queue_id: 1,
            trace,
            map: VaMap::default(),
            expected_target: 0,
            notif_live: 0,
            notif_id: 0,
            notif_port: 0,
            live_rids: vec![0; NATIVE_CALLS.len()],
            mem_targets: Vec::new(),
            setup_calls: 0,
            setup_mem_writes: 0,
            submits: std::sync::atomic::AtomicU64::new(0),
        };

        for step in NATIVE_STEPS.iter() {
            match *step {
                NativeStep::Call(i) => session.replay_call(i, &mut map)?,
                NativeStep::Mem(i) => session.replay_mem(&NATIVE_MEMS[i], &map)?,
                // The capture orders the expected-output mem op AFTER the
                // trap; submits happen in submit(), so skip the trap and
                // keep consuming steps.
                NativeStep::Trap => {}
            }
        }
        if session.expected_target == 0 {
            return Err(NativeError::NoExpectedTarget);
        }
        session.map = map;

        // Register OUR notification port against the queue id (the same
        // fix as NativeSession::setup_on — the captured replay never does
        // this and the job pipeline stalls after ~24 completions).
        if session.notif_live != 0 {
            // SAFETY: the port allocator returns a fresh send right;
            // conn is a live connection owned by this session.
            let port = unsafe { crate::ffi::IODataQueueAllocateNotificationPort() };
            if port != 0 {
                let kr = unsafe {
                    crate::ffi::IOConnectSetNotificationPort(
                        session.conn,
                        0,
                        port,
                        u64::from(session.notif_id),
                    )
                };
                if kr == 0 {
                    session.notif_port = port;
                    if trace {
                        eprintln!(
                            "batch: notification port {port:#x} registered (id {})",
                            session.notif_id
                        );
                    }
                } else if trace {
                    eprintln!("batch: IOConnectSetNotificationPort failed: {kr:#x}");
                }
            }
        }
        Ok(session)
    }

    fn replay_call(&mut self, index: usize, map: &mut VaMap) -> Result<()> {
        let call = &NATIVE_CALLS[index];
        let sin: Vec<u8> = match call.sin {
            Some(b) => {
                let mut v = b.to_vec();
                patch(&mut v, map);
                v
            }
            None => Vec::new(),
        };
        let scalars = call.scalars;
        if call.sout_sz as usize > SOUT_MAX {
            return Err(NativeError::OutTooBig(call.sout_sz as usize));
        }
        let mut sout = [0u8; SOUT_MAX];
        let mut sout_sz: usize = call.sout_sz as usize;
        // Same convention as NativeSession::replay_call: scalar-out NULL
        // (the captured calls declare scalar_out_cnt=0; passing a buffer
        // fails with 0xe00002c2).
        let kr = unsafe {
            crate::ffi::IOConnectCallMethod(
                self.conn,
                call.selector,
                if call.n_scalars > 0 { scalars.as_ptr() } else { std::ptr::null() },
                call.n_scalars,
                if sin.is_empty() {
                    std::ptr::null()
                } else {
                    sin.as_ptr().cast::<c_void>()
                },
                sin.len(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                if call.sout_sz > 0 {
                    sout.as_mut_ptr().cast::<c_void>()
                } else {
                    std::ptr::null_mut()
                },
                if call.sout_sz > 0 { &mut sout_sz } else { std::ptr::null_mut() },
            )
        };
        if kr != call.rc as i32 {
            return Err(NativeError::UnexpectedRc {
                index,
                selector: call.selector,
                got: kr,
                expected: call.rc,
            });
        }
        self.setup_calls += 1;

        // Live rid of every creation call (binding-domain identity).
        if call.selector == 0x09 && sout_sz >= 8 {
            let rid =
                (u64::from_le_bytes(sout[0..8].try_into().unwrap()) & 0xFFFF_FFFF) as u32;
            if index < self.live_rids.len() {
                self.live_rids[index] = rid;
            }
        }

        // Learn VA maps from the OUTs, exactly like NativeSession.
        if call.selector == 0x09 && sout_sz >= 0x30 && call.cap8 != 0 {
            let live8 = u64::from_le_bytes(sout[8..16].try_into().unwrap());
            let live16 = u64::from_le_bytes(sout[16..24].try_into().unwrap());
            map.add_range(call.cap8, live8, call.cap0x28);
            map.add(call.cap16, live16);
        } else if call.selector == 0x0e && sout_sz >= 8 && call.cap0 != 0 {
            let live0 = u64::from_le_bytes(sout[0..8].try_into().unwrap());
            map.add_range(call.cap0, live0, call.capsz as u64);
        } else if call.selector == 0x10 && sout_sz >= 8 && call.cap0 != 0 {
            let live0 = u64::from_le_bytes(sout[0..8].try_into().unwrap());
            map.add_range(call.cap0, live0, 0x4000);
            self.notif_live = live0;
            if sout_sz >= 12 {
                self.notif_id = u32::from_le_bytes(sout[8..12].try_into().unwrap());
            }
        } else if call.selector == 0x07 && sout_sz >= 8 {
            self.queue_id = u64::from_le_bytes(sout[0..8].try_into().unwrap());
        }
        Ok(())
    }

    fn replay_mem(&mut self, mem: &NativeMem, map: &VaMap) -> Result<()> {
        let mut data = mem.data.to_vec();
        patch(&mut data, map);
        let target = map.remap(mem.address);
        if self.trace {
            eprintln!(
                "batch: mem kind={} {:#x} -> target {:#x} size={}",
                mem.kind,
                mem.address,
                target,
                data.len()
            );
        }
        if mem.kind == 1 {
            // SAFETY: target is a kext-provided CPU mapping of a resource
            // registered on this connection (size >= len).
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), target as *mut u8, data.len());
            }
            self.mem_targets.push((mem.address, target, data.len()));
            self.setup_mem_writes += 1;
        } else if mem.kind == 3 {
            self.expected_target = target;
        }
        Ok(())
    }

    /// The queue id learned during setup (trap0's p1).
    pub fn queue_id(&self) -> u64 {
        self.queue_id
    }

    /// The expected-output size from the capture (the ground truth the
    /// batched submit must reproduce): 1024 B = 64 x 16 B for m6_batch.
    pub fn expected_len(&self) -> usize {
        NATIVE_MEMS.iter()
            .find(|m| m.kind == 3)
            .map_or(0, |m| m.data.len())
    }

    /// The captured expected output bytes.
    pub fn expected(&self) -> &'static [u8] {
        NATIVE_MEMS
            .iter()
            .find(|m| m.kind == 3)
            .map_or(&[][..], |m| m.data)
    }

    /// Zero the expected-output window in the live CPU mapping — so a
    /// re-submit's poll can only succeed if the GPU actually rewrote it.
    pub fn zero_output(&self, len: usize) -> Result<()> {
        if self.expected_target == 0 || len > self.expected_len() {
            return Err(NativeError::NoExpectedTarget);
        }
        // SAFETY: expected_target maps the output resource (>= expected_len).
        unsafe {
            std::ptr::write_bytes(self.expected_target as *mut u8, 0, len);
        }
        Ok(())
    }

    /// Dequeue pending completion entries (same mechanism as
    /// NativeSession::drain_notifications — an undrained ring stalls the
    /// kext's job pipeline). Returns the number drained.
    pub fn drain_notifications(&self) -> usize {
        if self.notif_live == 0 {
            return 0;
        }
        let mut drained = 0usize;
        // SAFETY: notif_live is the kext-shared IODataQueueMemory mapping
        // created by the 0x10 call on this connection; the entry buffer is
        // 256 bytes.
        unsafe {
            let q = self.notif_live as *mut c_void;
            let mut entry = [0u8; 256];
            loop {
                if crate::ffi::IODataQueueDataAvailable(q as *const c_void) == 0 {
                    break;
                }
                let mut size: u32 = entry.len() as u32;
                let kr = crate::ffi::IODataQueueDequeue(
                    q,
                    entry.as_mut_ptr().cast::<c_void>(),
                    &mut size,
                );
                if kr != 0 {
                    break;
                }
                drained += 1;
                if drained > 4096 {
                    break; // runaway guard
                }
            }
        }
        drained
    }

    /// Like [`drain_notifications`](Self::drain_notifications), but returns
    /// each entry's (start_ns, end_ns, status) — the kext's per-job
    /// completion record. A non-zero status is the job's error code.
    pub fn drain_notifications_verbose(&self) -> Vec<(u64, u64, u64)> {
        if self.notif_live == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        // SAFETY: notif_live is the kext-shared IODataQueueMemory mapping;
        // the entry buffer is 256 bytes.
        unsafe {
            let q = self.notif_live as *mut c_void;
            let mut entry = [0u8; 256];
            loop {
                if crate::ffi::IODataQueueDataAvailable(q as *const c_void) == 0 {
                    break;
                }
                let mut size: u32 = entry.len() as u32;
                let kr = crate::ffi::IODataQueueDequeue(
                    q,
                    entry.as_mut_ptr().cast::<c_void>(),
                    &mut size,
                );
                if kr != 0 {
                    break;
                }
                let start_ns = u64::from_le_bytes(entry[0x08..0x10].try_into().unwrap());
                let end_ns = u64::from_le_bytes(entry[0x10..0x18].try_into().unwrap());
                let status = u64::from_le_bytes(entry[0x18..0x20].try_into().unwrap());
                out.push((start_ns, end_ns, status));
                if out.len() > 4096 {
                    break;
                }
            }
        }
        out
    }

    /// Submit the captured batched job: ONE IOConnectTrap4 carrying the
    /// capture's snap {record_type, submit_flags, cb0, cb1}. Returns the
    /// submit wall time. The kext accepted the job when this returns 0 —
    /// GPU completion is observed via the output window / notifications.
    pub fn submit(&self) -> Result<u64> {
        self.drain_notifications();
        let t = Instant::now();
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: raw is a fresh out-param; 16 <= align, size sane.
        let prc = unsafe { crate::native::sys::posix_memalign(&mut raw, 16, 0x140) };
        if prc != 0 || raw.is_null() {
            return Err(NativeError::Alloc);
        }
        let base = raw as usize;
        // SAFETY: raw points at 0x140 bytes of fresh allocation.
        unsafe {
            std::ptr::write_bytes(raw as *mut u8, 0, 0x140);
            let (rtype, flags) = (NATIVE_TRAP.2, NATIVE_TRAP.3);
            core::ptr::write_unaligned(base as *mut u32, rtype);
            core::ptr::write_unaligned((base + 0x04) as *mut u32, flags);
            core::ptr::write_unaligned((base + 0x10) as *mut u64, (base + 0x90) as u64);
            core::ptr::write_unaligned((base + 0x18) as *mut u64, (base + 0xC0) as u64);
        }
        let kr = unsafe {
            crate::native::sys::IOConnectTrap4(
                self.conn,
                0,
                self.queue_id as usize,
                NATIVE_TRAP.0 as usize,
                base,
                base + NATIVE_TRAP.1 as usize,
            )
        };
        let elapsed = t.elapsed().as_nanos() as u64;
        // SAFETY: raw came from the aligned allocator; the kext consumed
        // the snap synchronously (trap0 returned).
        unsafe { crate::native::sys::free(raw) };
        if kr != 0 {
            return Err(NativeError::Iokit("trap0", kr));
        }
        self.submits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(elapsed)
    }

    /// Overwrite the restored command-stream region with a stream built at
    /// runtime by [`crate::batch_stream::author_stream`] — dxdirect's own
    /// multi-dispatch bytes, not the captured ones. The GPU executes the
    /// authored stream on the next [`submit`](Self::submit).
    ///
    /// `dispatches` must be 64: the descriptor bindings set up during
    /// setup and the per-dispatch parameter rule (base 0xe1ba0, stride 32)
    /// are pinned to the captured add workload; a different count needs
    /// matching bindings (the authoring frontier). The authored bytes are
    /// byte-identical to the captured stream for N=64 (pinned by
    /// `batch_stream::tests::authored_stream_matches_the_capture`), so this
    /// is the same GPU work — generated by dxdirect rather than read back.
    pub fn write_authored_stream(&mut self, dispatches: usize) -> Result<()> {
        use crate::batch_stream::{author_stream, TEMPLATE};
        // The command-stream region: the `11 05`-headed resource.
        let mem = NATIVE_MEMS
            .iter()
            .find(|m| m.kind == 1 && m.data.starts_with(&TEMPLATE[..2]))
            .ok_or(NativeError::NoResource("command stream region"))?;
        // Its live CPU target, recorded during setup.
        let target = self
            .mem_targets
            .iter()
            .find(|(addr, _, _)| *addr == mem.address)
            .map(|&(_, t, _)| t)
            .ok_or(NativeError::NoResource("command stream target"))?;
        let stream = author_stream(dispatches);
        // SAFETY: target is the kext-provided CPU mapping of the stream
        // resource (size >= stream.len()); the authored bytes are the same
        // command grammar setup restored, with the per-dispatch parameter
        // written at runtime.
        unsafe {
            std::ptr::copy_nonoverlapping(stream.as_ptr(), target as *mut u8, stream.len());
        }
        Ok(())
    }

    /// Submits issued on this session.
    pub fn submits(&self) -> u64 {
        self.submits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Poll the output window until it equals the captured expected bytes
    /// or `timeout` elapses. Returns true on bit-exact match.
    pub fn verify(&self, timeout: Duration) -> Result<bool> {
        let expected = self.expected();
        if expected.is_empty() || self.expected_target == 0 {
            return Err(NativeError::NoExpectedTarget);
        }
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: expected_target is a live CPU mapping of the output
            // resource registered on this connection.
            let actual = unsafe {
                let mut buf = vec![0u8; expected.len()];
                std::ptr::copy_nonoverlapping(
                    self.expected_target as *const u8,
                    buf.as_mut_ptr(),
                    expected.len(),
                );
                buf
            };
            if actual == expected {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Copy `buf.len()` bytes from the live output window (the CPU mapping
    /// of the expected-output resource). For C-ABI consumers (the Vulkan
    /// ICD's compute self-test): `buf.len()` must be <= `expected_len()`.
    pub fn read_output(&self, buf: &mut [u8]) -> Result<()> {
        if self.expected_target == 0 || buf.len() > self.expected_len() {
            return Err(NativeError::NoExpectedTarget);
        }
        // SAFETY: expected_target maps the output resource (>= expected_len).
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.expected_target as *const u8,
                buf.as_mut_ptr(),
                buf.len(),
            );
        }
        Ok(())
    }

    /// The live rid of creation call `index` (0 when not a creation).
    pub fn live_rid(&self, index: usize) -> u32 {
        self.live_rids.get(index).copied().unwrap_or(0)
    }

    /// (captured VA, live VA, length) of every restored kind-1 mem op.
    pub fn mem_targets(&self) -> &[(u64, u64, usize)] {
        &self.mem_targets
    }

    /// Setup statistics (calls replayed, resources restored).
    pub fn setup_stats(&self) -> (usize, usize) {
        (self.setup_calls, self.setup_mem_writes)
    }
}

impl Drop for BatchSession {
    fn drop(&mut self) {
        // SAFETY: conn/service are live handles owned by this session.
        unsafe {
            crate::ffi::IOServiceClose(self.conn);
            if self.service != 0 {
                crate::ffi::IOObjectRelease(self.service);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// dxdirect runs its own AUTHORED workload: build the 64-dispatch
    /// stream at runtime (`batch_stream::author_stream`), write it into the
    /// restored stream region, submit through the native trap0 path, and
    /// verify the GPU produced the add result. The authored bytes are
    /// byte-identical to the captured stream for N=64 (pinned by
    /// `batch_stream::tests::authored_stream_matches_the_capture`), so this
    /// is the same GPU work generated by dxdirect rather than read back.
    ///
    /// Ignored by default (submits GPU work); run on the M6 host:
    ///   cargo test -p dxd-agx --lib native_batch -- --ignored --nocapture
    #[test]
    #[ignore = "submits GPU work on the M6 host"]
    fn authored_stream_runs_on_gpu() {
        let mut session = BatchSession::setup(false).expect("setup");
        session
            .write_authored_stream(64)
            .expect("write authored stream");
        let len = session.expected_len();
        session.zero_output(len).expect("zero output");
        session.submit().expect("submit");
        let ok = session.verify(Duration::from_secs(2)).expect("verify");
        assert!(ok, "the authored stream did not produce the add result");
    }
}
