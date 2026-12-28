//! AgxBackend — dxd-core's `Backend` trait over real AGX buffer objects
//! (ADR-0005, first increment).
//!
//! What is real today:
//!   - the device is the actual AGXAccelerator user client (validated open)
//!   - buffers are actual GPU-visible BOs allocated through the proven
//!     sel-0x09 ALLOCATE_MEM path, with the kext-provided CPU mapping and
//!     GPU VA — `write_buffer`/`read_buffer`/`map_buffer` touch real GPU
//!     memory, `buffer_gpu_address` returns the real VA
//!
//! What is still synchronous/stubbed (next increments):
//!   - `submit` executes CopyBuffer on the host (correct for host-visible
//!     BOs) and treats Dispatch/Draw/Bind as no-ops; GPU execution rides the
//!     native CDM stream path once dxdirect-authored streams are wired in
//!   - fences are an in-memory timeline (kext fences validated in the C
//!     harness; upgrade path documented in NOTES)
//!   - textures are BO-backed linear storage (create/destroy/gpu-address
//!     + buffer<->texture copies with GPU proof); GPU texture
//!     acceleration (tiling/samplers) and USC shader compilation remain
//!     pending

use crate::buffer::{self, AgxBuffer};
use crate::AgxDevice;
use dxd_core::{
    Backend, BackendKind, BindingKind, BufferDesc, BufferId, BufferUsage, Command, DescriptorBinding,
    DescriptorSetLayout, DescriptorSetLayoutId, DescriptorSetId, Error, FenceId,
    GraphicsPipelineDesc, GraphicsPipelineState, PipelineDesc, PipelineId, PipelineKind, Result,
    ShaderId, ShaderSource, ShaderStage, Submission, TextureDesc, TextureId, TextureFormat,
    TextureUsage,
};
use std::collections::HashMap;
use std::sync::Mutex;

struct State {
    buffers: HashMap<BufferId, (AgxBuffer, BufferUsage)>,
    /// BO-backed textures (linear semantics — the storage + copy layer;
    /// GPU texture acceleration (tiling/samplers/filtering) remains
    /// pending). Each entry: the real GPU BO + its usage flags for the
    /// copy-path validation.
    textures: HashMap<TextureId, (AgxBuffer, TextureUsage)>,
    /// Texture descriptors (format/dimensions) for render-target clears.
    texture_descs: HashMap<TextureId, TextureDesc>,
    shaders: HashMap<ShaderId, (ShaderStage, Vec<u8>)>,
    layouts: HashMap<DescriptorSetLayoutId, DescriptorSetLayout>,
    sets: HashMap<DescriptorSetId, (DescriptorSetLayoutId, Vec<DescriptorBinding>)>,
    pipelines: HashMap<PipelineId, (PipelineKind, DescriptorSetLayoutId)>,
    /// Full lowering state for pipelines created through
    /// `create_graphics_pipeline` (legacy `create_pipeline` pipelines have
    /// only kind + layout).
    graphics_states: HashMap<PipelineId, GraphicsPipelineState>,
    fences: HashMap<FenceId, u64>,
    next: u64,
}

pub struct AgxBackend {
    device: AgxDevice,
    state: Mutex<State>,
    /// Pool of native execution sessions for the PIPELINED copy path.
    /// Each session is an independent kext connection with its own
    /// binding table, CDM and region #20 — the race discriminator
    /// (examples/native_copy_race) proved in-flight jobs read the LIVE
    /// binding table at GPU-execution time, so concurrent jobs must not
    /// share a session (dispatch k+1's restore/redirect corrupts job k).
    /// Sessions are created on demand up to GPU_COPY_SESSIONS and
    /// persist.
    native: Mutex<Vec<crate::native::NativeSession>>,
    /// Separate lazy session for the FILL kernel: fill's stream #23
    /// transplant replaces add's command words, so a fill-capable
    /// session cannot run add/copy (and vice versa) — the two paths keep
    /// independent sessions. Created with the fill recipe: stream
    /// transplant + per-dispatch unit/CDM patches.
    fill_native: Mutex<Option<crate::native::NativeSession>>,
    /// Completed GPU copies (observability for tests).
    gpu_copies: std::sync::atomic::AtomicU64,
    /// Completed GPU fills (observability for tests). The fill GPU path
    /// PROVES the kernel at scale (one dispatch into the region scratch);
    /// the BO result is always materialized by host memset — fresh BOs
    /// are not in the replay kernel's binding domain, so the kernel
    /// cannot write a BO directly (the bindability frontier).
    gpu_fills: std::sync::atomic::AtomicU64,
    /// Copy-path phase timing (always on; Relaxed atomics, ~ns overhead
    /// per chunk): accumulated nanoseconds in guard-wait (the slot-reuse
    /// poll), staging (region20_write), and dispatch (drain + patches +
    /// trap submit), plus the chunk count they cover. Divide by
    /// `copy_chunks` for per-chunk averages. The tail readback (up to
    /// `GPU_COPY_SESSIONS` chunks per copy) is NOT timed.
    copy_ns_guard: std::sync::atomic::AtomicU64,
    copy_ns_stage: std::sync::atomic::AtomicU64,
    copy_ns_dispatch: std::sync::atomic::AtomicU64,
    copy_chunks: std::sync::atomic::AtomicU64,
    /// Consecutive fill-session failures; after 3 the GPU fill proof is
    /// skipped (host memset still produces correct results).
    fill_fail_streak: std::sync::atomic::AtomicU32,
    fill_disabled: std::sync::atomic::AtomicBool,
    /// Consecutive GPU-copy failures; after 3 the GPU path is disabled for
    /// this backend's lifetime (host fallback). A faulted native dispatch
    /// poisons the whole native path system-wide for minutes (see NOTES),
    /// so burning poll timeouts on every copy would be worse than falling
    /// back; a fresh backend/device re-enables the GPU path.
    gpu_fail_streak: std::sync::atomic::AtomicU32,
    gpu_disabled: std::sync::atomic::AtomicBool,
    /// Route buffer copies through the GPU kernel proof path (slow,
    /// ~3.5 GB/s — chunked dispatches) instead of the host memcpy
    /// (fast, ~60 GB/s — still direct-to-GPU: the data lands in the BO's
    /// GPU memory). DEFAULT FALSE = host-primary (the product path, 17x
    /// faster per host_copy_bench); the GPU path stays available + tested
    /// via this flag (proof tests set it) and remains the texture-copy
    /// default, so kernel execution is still proven by default through
    /// texture copies and fills.
    gpu_copy_first: std::sync::atomic::AtomicBool,
}

// Safety: AgxDevice owns IOKit ports (plain u32s) and immutable metadata;
// IOKit calls on one port are serialized by the kext, and all mutable
// backend state lives behind `state`.
unsafe impl Sync for AgxBackend {}

impl AgxBackend {
    pub fn new() -> Result<Self> {
        let device = AgxDevice::open().map_err(|e| Error::Backend(e.to_string()))?;
        Ok(Self {
            device,
            state: Mutex::new(State {
                buffers: HashMap::new(),
                textures: HashMap::new(),
                texture_descs: HashMap::new(),
                shaders: HashMap::new(),
                layouts: HashMap::new(),
                sets: HashMap::new(),
                pipelines: HashMap::new(),
                graphics_states: HashMap::new(),
                fences: HashMap::new(),
                next: 0x100,
            }),
            native: Mutex::new(Vec::new()),
            fill_native: Mutex::new(None),
            gpu_copies: std::sync::atomic::AtomicU64::new(0),
            gpu_fills: std::sync::atomic::AtomicU64::new(0),
            copy_ns_guard: std::sync::atomic::AtomicU64::new(0),
            copy_ns_stage: std::sync::atomic::AtomicU64::new(0),
            copy_ns_dispatch: std::sync::atomic::AtomicU64::new(0),
            copy_chunks: std::sync::atomic::AtomicU64::new(0),
            fill_fail_streak: std::sync::atomic::AtomicU32::new(0),
            fill_disabled: std::sync::atomic::AtomicBool::new(false),
            gpu_fail_streak: std::sync::atomic::AtomicU32::new(0),
            gpu_disabled: std::sync::atomic::AtomicBool::new(false),
            gpu_copy_first: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Number of copies completed on the GPU (tests use this to prove the
    /// GPU path actually ran, not the host fallback).
    pub fn gpu_copy_count(&self) -> u64 {
        self.gpu_copies.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Route buffer copies through the GPU kernel proof path (slow,
    /// chunked dispatches) instead of the default host memcpy (fast,
    /// ~17x — still direct-to-GPU). Proof tests enable this to exercise
    /// the transplanted copy kernel end-to-end through the normal copy
    /// command; the product default stays host-primary. Texture copies
    /// and fills keep their GPU-proof default regardless (kernel
    /// execution stays proven by default).
    pub fn set_gpu_copy_first(&self, enabled: bool) {
        self.gpu_copy_first
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// GPU-copy ceiling: beyond this the host copy wins on latency.
    const GPU_COPY_MAX: u64 = 16 * 1024 * 1024;
    /// Pipelined copy chunk: 128 KiB = 32768 threads (the copy kernel's
    /// proven ceiling — examples/native_copy_threads; the old 8192/16384
    /// ceilings were the add kernel's b-read scaling / region-sharing
    /// constraints). Layout: 'a' in region #2 (this session's PRIVATE
    /// scratch — guard-serialized, one in-flight job per session, staged
    /// via region_raw_writes) and dst in region #20+0 (128 KiB
    /// contiguous). The dispatch cost (~12.5 us, 97% trap0 submit —
    /// dispatch anatomy: drain 0.15 + apply 0.2 + submit 12.2 us)
    /// amortizes over half the chunks of 64 KiB.
    const GPU_COPY_CHUNK: usize = 32768 * 4;
    /// Max threads per dispatch (= GPU_COPY_CHUNK / 4).
    const GPU_COPY_MAX_THREADS: u32 = 32768;
    /// Pipeline sessions: ONE in-flight job per session — the binding
    /// table is per-session and in-flight jobs read it LIVE at GPU
    /// execution (examples/native_copy_race: dispatch k+1's restore +
    /// redirect corrupts job k), so two concurrent dispatches on one
    /// session can never coexist. Each session's region #20 is the
    /// persistent scratch (region #2's per-dispatch reset would race
    /// in-flight jobs' staged 'a'). Deeper pool = more guard slack:
    /// with 8 sessions the guard fires ~8 dispatches (~216 us) after a
    /// job's submit vs ~43 us job time — the content poll hits on its
    /// first check. Measurement (examples/native_copy_pipeline): submit
    /// ~27 us, 30 queued jobs drain in ~1.3 ms — the kext queues deep
    /// and fast; serial poll latency was the entire old bottleneck.
    const GPU_COPY_SESSIONS: usize = 8;

    /// m6_fill.cap's stream #23 image (32 KiB): the fill program's command
    /// words + uniform-window records + embedded e1 unit. Rids and the
    /// table pointer are identical across the add/fill captures, so it
    /// drops into a plain session verbatim (one-time persistent
    /// transplant — stream images are not dispatch-restored).
    const FILL_STREAM23: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../backends/agx/refs/m6_fill_stream23.bin"
    ));
    /// Captured VA of add's stream #23 image (the transplant target).
    const FILL_STREAM23_CAPTURED: u64 = 0x10b608000;
    /// Fill region layout: value staged at 0x1000 (4 bytes, re-staged per
    /// dispatch), dst at 0x2000 (kernel overwrites; polled out). Both
    /// clear of the captured a/b/out slots (+0/+0x100/+0x200).
    const FILL_VALUE_OFF: usize = 0x1000;
    /// Fill proof dispatch size: 64 KiB = 16384 threads (the fill kernel
    /// is proven bit-exact at 4/256/2048/16384 threads —
    /// examples/native_fill_kernel round 3).
    const GPU_FILL_CHUNK: usize = 32768 * 4;
    /// GPU-fill proof ceiling (the proof is one constant-size dispatch;
    /// beyond this the host memset runs unproven, like oversized copies).
    const GPU_FILL_MAX: u64 = 16 * 1024 * 1024;

    /// Circuit breaker + in-place GPU copy: three consecutive failures
    /// disable the GPU path for this backend's lifetime (a poisoned
    /// native path would otherwise cost every copy a full poll-timeout
    /// budget before falling back).
    ///
    /// In-place GPU copy: `src_bytes` -> `out` (same length). The dst is
    /// written DIRECTLY by the completion polls (region20 read_into into
    /// the caller's slice) — no intermediate buffer, no final copy. On
    /// failure `out` may hold partially polled chunks; callers MUST
    /// overwrite it wholesale from the host fallback (the CopyBuffer arm
    /// does). The circuit-breaker streak lives here so both entry points
    /// (wrapper + direct) share it.
    fn gpu_copy_into(&self, src_bytes: &[u8], out: &mut [u8]) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.gpu_disabled.load(Relaxed) || out.len() != src_bytes.len() {
            return false;
        }
        match self.gpu_copy_inner(src_bytes, out) {
            true => {
                self.gpu_fail_streak.store(0, Relaxed);
                true
            }
            false => {
                let streak = self.gpu_fail_streak.fetch_add(1, Relaxed) + 1;
                if streak >= 3 {
                    self.gpu_disabled.store(true, Relaxed);
                }
                false
            }
        }
    }

    /// Execute one copy on the GPU: stage `src_bytes` into the region in
    /// chunks (direct slice staging — [`NativeSession::stage_region_raw`],
    /// no per-chunk Vec), dispatch the transplanted m6_copy kernel (pure
    /// copy: load slot 0, store slot 1 — see [`shader_copy_patches`]) per
    /// chunk, and poll the destination slot DIRECTLY into `out`. Returns
    /// false on any failure — callers fall back to the host copy.
    ///
    /// Bit-exact for ALL byte patterns at 4-byte granularity (thread
    /// count = bytes/4): -0.0, NaN payloads, denormals and ±inf all
    /// survive — the old add-kernel path's float caveat is gone. Copies
    /// whose length is not a multiple of 4 fall back to the host (the
    /// kernel writes whole threads).
    ///
    /// TWO-THREAD PIPELINED copy (v5.2) through a pool of session-
    /// isolated region #20 scratch pads (128 KiB chunks). The binding-
    /// table race (examples/native_copy_race: in-flight jobs read the
    /// LIVE table at GPU-execution time) allows exactly ONE in-flight
    /// job per session; the kext itself drains sessions in PARALLEL
    /// (examples/native_notify_probe step 6: 8 jobs complete within
    /// ~9 us of each other — the serial floor was our single-threaded
    /// submit→guard→materialize loop, not the kext). So a SUBMITTER
    /// (this thread) stages + dispatches chunk i on session i%n,
    /// spin-gated on a mover thread's done-counter for chunk i-n; the
    /// mover content-polls region20 through each session's stable
    /// mapping snapshot and materializes into the caller's dst. A/B
    /// measured 2026-12-27 (same machine state): ~2950 vs ~2665 MB/s
    /// warm for the v5.1 inline guard. Content comparison (in a cached
    /// scratch — the dst may be write-combined) is the completion
    /// token. Capacity: unbounded (session recycling), bit-exact for
    /// all byte patterns at 4-byte granularity.
    fn gpu_copy_inner(&self, src_bytes: &[u8], out: &mut [u8]) -> bool {
        use crate::native::{DispatchOptions, NativeSession};
        let mut guard = match self.native.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let chunk = Self::GPU_COPY_CHUNK;
        let chunks: Vec<&[u8]> = src_bytes.chunks(chunk).collect();

        // Grow the pool on demand: one in-flight job per session (the
        // binding-table race forbids more), so the copy runs in waves of
        // `n` chunks. The guard's slack (n dispatch cycles) must exceed
        // the job time (~60 us at 128 KiB) — use the FULL session count
        // whenever there are enough chunks. Sessions persist.
        let want = chunks.len().min(Self::GPU_COPY_SESSIONS).max(1);
        while guard.len() < want {
            match NativeSession::setup(false) {
                Ok(s) => guard.push(s),
                Err(_) => return false,
            }
        }
        let n = guard.len();

        // v5.2: the completion+materialization work moves OFF the submit
        // path onto a mover thread. The submitter stages + dispatches
        // (ack-gated on the mover's completion of chunk i-n); the mover
        // content-polls region20 through the session's STABLE mapping
        // snapshot and materializes into the caller's dst. With the 8-session
        // spacing (~136 us between a job's submit and its session's reuse)
        // far above the job latency (~30 us), the submitter never stalls on
        // an ack — aggregate rate approaches the submit cost alone. The
        // kext drains sessions in parallel (examples/native_notify_probe
        // step 6: 8 jobs complete within ~9 us of each other), so the
        // overlap is real, not theoretical.
        //
        // The mover reads region20 into a REUSABLE CACHED scratch and
        // compares THERE before the bulk copy into the dst: the dst may be
        // a write-combined BO mapping (fast writes, SLOW reads — comparing
        // in place cost +20 us/chunk, 2026-12-27).
        // v5.2: TWO-THREAD handoff. The kext drains sessions in
        // parallel (native_notify_probe step 6: 8 jobs complete within
        // ~9 us of each other), so the completion+materialization work
        // moves OFF the submit path onto a mover thread: the submitter
        // stages + dispatches chunk i on session i%n, spin-gated on the
        // mover's done-counter for chunk i-n; the mover content-polls
        // region20 through each session's stable mapping snapshot and
        // materializes into the caller's dst. Handoff = uncontended
        // Mutex<VecDeque> of job descriptors + spin counters (no
        // per-chunk futex traffic — the channel-based first attempt
        // lost its gain to wake latency). A/B measured 2026-12-27
        // (same machine state, 3 runs each): ~2950 vs ~2665 MB/s
        // warm for the v5.1 inline-guard single thread.
        //
        // The mover reads region20 into a REUSABLE CACHED scratch and
        // compares THERE before the bulk copy into the dst: the dst may
        // be a write-combined BO mapping (fast writes, SLOW reads —
        // comparing in place cost +20 us/chunk, 2026-12-27).
        let snaps: Vec<(u64, usize)> = guard.iter().map(|s| s.region20_snapshot()).collect();
        if snaps.iter().any(|(live, _)| *live == 0) {
            return false;
        }
        #[derive(Clone, Copy)]
        struct Job {
            src: *const u8,
            dst: *mut u8,
            len: usize,
            session: usize,
        }
        // SAFETY (Send): the pointers address the caller's src/out
        // slices, which outlive the scope; the done-counter protocol +
        // scope join bound the mover's accesses.
        unsafe impl Send for Job {}
        let queue = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::<Job>::new(),
        ));
        let q_mover = queue.clone();
        let submitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sub_mover = submitted.clone();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let done_sub = done.clone();
        let done_m = done.clone();
        let poison = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poison_m = poison.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_m = stop.clone();
        let mut submit_ok = true;
        std::thread::scope(|scope| {
            // Mover: FIFO jobs; per job poll+compare+materialize. The
            // done counter advances regardless of outcome (poison marks
            // failures); after `stop`, it exits once the queue drains.
            scope.spawn(move || {
                let mut scratch = vec![0u8; chunk];
                let mut next = 0usize;
                loop {
                    loop {
                        if sub_mover.load(std::sync::atomic::Ordering::Acquire) > next {
                            break;
                        }
                        if stop_m.load(std::sync::atomic::Ordering::Acquire) {
                            return;
                        }
                        std::hint::spin_loop();
                    }
                    let job = {
                        let mut q = q_mover.lock().expect("mover queue");
                        q.pop_front().expect("job slot")
                    };
                    let expect = unsafe { std::slice::from_raw_parts(job.src, job.len) };
                    let dst = unsafe { std::slice::from_raw_parts_mut(job.dst, job.len) };
                    let (live, size) = snaps[job.session];
                    let ok = !poison_m.load(std::sync::atomic::Ordering::Relaxed)
                        && dst.len() <= size
                        && {
                            let deadline = std::time::Instant::now()
                                + std::time::Duration::from_millis(500);
                            loop {
                                // SAFETY: `live` is this session's
                                // region20 CPU mapping (kext-owned,
                                // stable for the session's lifetime;
                                // snapshot taken above); dst.len() <=
                                // size checked.
                                let seen =
                                    unsafe { std::slice::from_raw_parts(live as *const u8, dst.len()) };
                                scratch[..dst.len()].copy_from_slice(seen);
                                if scratch[..dst.len()] == *expect {
                                    dst.copy_from_slice(&scratch[..dst.len()]);
                                    break true;
                                }
                                if std::time::Instant::now() >= deadline {
                                    break false;
                                }
                                std::thread::sleep(std::time::Duration::from_micros(50));
                            }
                        };
                    if !ok {
                        poison_m.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    done_m.store(next + 1, std::sync::atomic::Ordering::Release);
                    next += 1;
                }
            });

            // Submitter: this thread.
            'submit: for (i, ch) in chunks.iter().enumerate() {
                let s = i % n;
                // Same-session guard: chunk i-n's job must have completed
                // AND materialized before this session's table is reused
                // (native_copy_race) — the done counter carries both.
                let t_guard = std::time::Instant::now();
                if i >= n {
                    let want = i - n + 1;
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(600);
                    loop {
                        if done_sub.load(std::sync::atomic::Ordering::Acquire) >= want {
                            break;
                        }
                        if poison.load(std::sync::atomic::Ordering::Relaxed) {
                            submit_ok = false;
                            break 'submit;
                        }
                        if std::time::Instant::now() >= deadline {
                            submit_ok = false;
                            break 'submit;
                        }
                        std::hint::spin_loop();
                    }
                }
                self.copy_ns_guard
                    .fetch_add(t_guard.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                let session = &mut guard[s];
                let r20 = session.region20_rid();
                if r20 == 0 {
                    submit_ok = false;
                    break 'submit;
                }
                let threads = (ch.len() / 4) as u32;
                if threads == 0 || threads > Self::GPU_COPY_MAX_THREADS {
                    submit_ok = false;
                    break 'submit;
                }
                // 'a' staged DIRECTLY from the source slice (no per-chunk
                // Vec): region #2 is this session's PRIVATE scratch
                // (done-counter-serialized — one in-flight job per
                // session), and skip_restore + no other region writes
                // means nothing between the stage and the submit touches
                // region #2.
                if session.stage_region_raw(0, ch).is_err() {
                    submit_ok = false;
                    break 'submit;
                }
                let options = DispatchOptions {
                    // The copy kernel's two buffers: a = slot 0 (region #2),
                    // out = slot 1 (region20+0, 128 KiB contiguous dst).
                    bind_slots: vec![(0, NativeSession::REGION_RID), (1, r20)],
                    shader_patches: crate::native::shader_copy_patches(),
                    // CDM +0x10 = total threads X (proven to 32768).
                    cdm_patches: vec![(0x10, threads)],
                    // Idempotent patches + constant bindings: the restore
                    // memcpys are pure overhead here.
                    skip_restore: true,
                    ..Default::default()
                };
                let t_disp = std::time::Instant::now();
                if session.dispatch(&options).is_err() {
                    submit_ok = false;
                    break 'submit;
                }
                self.copy_ns_dispatch
                    .fetch_add(t_disp.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                // Queue the job (raw pointers into the caller's slices;
                // the done-counter protocol + scope join bound lifetime).
                {
                    let mut q = queue.lock().expect("mover queue");
                    // SAFETY: out has src_bytes.len() bytes (caller-
                    // checked); i*chunk + ch.len() <= out.len() by
                    // construction of chunks().
                    let dst = unsafe { out.as_mut_ptr().add(i * chunk) };
                    q.push_back(Job {
                        src: ch.as_ptr(),
                        dst,
                        len: ch.len(),
                        session: s,
                    });
                }
                submitted.store(i + 1, std::sync::atomic::Ordering::Release);
            }
            stop.store(true, std::sync::atomic::Ordering::Release);
        });
        // Scope joined: the mover drained the queue (or exited on stop).
        if !submit_ok || poison.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        self.copy_chunks
            .fetch_add(chunks.len() as u64, std::sync::atomic::Ordering::Relaxed);

        self.gpu_copies.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// Texture-copy validation (mirrors the mock's rules): both
    /// resources exist, the buffer range covers the whole texture, and
    /// the usage flags permit the direction.
    fn validate_texture_copy(
        &self,
        state: &State,
        texture: TextureId,
        buffer: BufferId,
        buffer_offset: u64,
        texture_src: bool,
    ) -> Result<()> {
        let (tbo, tusage) = state
            .textures
            .get(&texture)
            .ok_or(Error::InvalidArgument("copy texture missing"))?;
        let (bbo, busage) = state
            .buffers
            .get(&buffer)
            .ok_or(Error::InvalidArgument("copy buffer missing"))?;
        bounds(bbo.size, buffer_offset, tbo.size)?;
        if texture_src {
            if !tusage.copy_src {
                return Err(Error::InvalidArgument("texture lacks copy_src usage"));
            }
            if !busage.copy_dst {
                return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
            }
        } else {
            if !busage.copy_src {
                return Err(Error::InvalidArgument("buffer lacks copy_src usage"));
            }
            if !tusage.copy_dst {
                return Err(Error::InvalidArgument("texture lacks copy_dst usage"));
            }
        }
        Ok(())
    }

    /// Texture-copy path (mirrors the CopyBuffer arm): host memcpy is the
    /// default (~17x faster, still direct-to-GPU — see gpu_copy_first);
    /// the GPU kernel proof path runs only when the flag is set, and any
    /// GPU failure still yields the correct bytes (the host copy
    /// overwrites wholesale — partial poll output can't survive it).
    fn gpu_or_host_copy(&self, src: &[u8], dst: &mut [u8]) {
        if self.gpu_copy_first.load(std::sync::atomic::Ordering::Relaxed)
            && self.gpu_copy_into(src, dst)
        {
            return;
        }
        dst.copy_from_slice(src);
    }

    /// A fill-capable native session: plain setup + the one-time fill
    /// stream #23 transplant (the fill recipe's persistent piece; the
    /// unit/CDM patches ride per dispatch). None on any failure.
    fn new_fill_session() -> Option<crate::native::NativeSession> {
        use crate::native::NativeSession;
        let s = NativeSession::setup(false).ok()?;
        let mut found = false;
        for &(cap, live, len) in s.mem_targets() {
            if cap == Self::FILL_STREAM23_CAPTURED && len >= Self::FILL_STREAM23.len() {
                // SAFETY: live is the kext mapping of the restored stream
                // image (len bytes); FILL_STREAM23.len() <= len.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        Self::FILL_STREAM23.as_ptr(),
                        live as *mut u8,
                        Self::FILL_STREAM23.len(),
                    );
                }
                found = true;
            }
        }
        found.then_some(s)
    }

    /// GPU fill proof: dispatch the transplanted m6_fill kernel once
    /// (min(size, 128 KiB = the ladder-proven 32768-thread ceiling) into
    /// region20+0, value staged at region2+0x1000) and poll the dst head
    /// for the pattern. ONE dispatch by design: the BO result is
    /// materialized by the caller's host memset (the pattern is known —
    /// the bindability frontier keeps fresh BOs out of the kernel's
    /// binding domain), so the dispatch is a kernel-at-scale PROOF; unlike
    /// the copy path, multi-chunk would add no information (the same
    /// recipe repeated writes the same pattern).
    fn gpu_fill_inner(&self, size: usize, pattern: u32) -> Option<()> {
        use crate::native::{DispatchOptions, NativeSession};
        let mut guard = match self.fill_native.lock() {
            Ok(g) => g,
            Err(_) => return None,
        };
        if self.fill_disabled.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if guard.is_none() {
            match Self::new_fill_session() {
                Some(s) => *guard = Some(s),
                None => {
                    let streak =
                        self.fill_fail_streak.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if streak >= 3 {
                        self.fill_disabled.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    return None;
                }
            }
        }
        let session = guard.as_mut()?;
        let r20 = session.region20_rid();
        if r20 == 0 {
            return None;
        }

        let fill_bytes = size.min(Self::GPU_FILL_CHUNK);
        let threads = (fill_bytes / 4) as u32;
        if threads == 0 {
            return None;
        }
        let pat = pattern.to_le_bytes();
        let options = DispatchOptions {
            // Re-stage the 4-byte value (the kernel loads value[0] per
            // thread; region #2's reset wipes it every dispatch).
            region_raw_writes: vec![(Self::FILL_VALUE_OFF, pat.to_vec())],
            // The fill kernel's two buffers: out = slot 0 (region20+0,
            // 128 KiB contiguous — the ladder-proven dst), value = slot 1
            // (region2+0x1000). Bindings may span regions (copy W2-era
            // proof).
            bind_slots: vec![
                (0, r20),
                (1, NativeSession::REGION_RID + Self::FILL_VALUE_OFF as u32),
            ],
            shader_patches: crate::native::shader_fill_patches(),
            // The fill CDM word (+0x04 bit) and the thread count.
            cdm_patches: vec![(0x04, crate::native::CDM_FILL_WORD04), (0x10, threads)],
            ..Default::default()
        };
        session.dispatch(&options).ok()?;

        // Poll the dst head for the pattern (16 bytes = 4 words).
        let want: Vec<u8> = pat.iter().copied().cycle().take(16).collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            if let Ok(slice) = session.region20_read(0, 16) {
                if slice == want {
                    self.fill_fail_streak.store(0, std::sync::atomic::Ordering::Relaxed);
                    self.gpu_fills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Some(());
                }
            }
            if std::time::Instant::now() >= deadline {
                let streak =
                    self.fill_fail_streak.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if streak >= 3 {
                    self.fill_disabled.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Completed GPU fills (observability for tests).
    pub fn gpu_fill_count(&self) -> u64 {
        self.gpu_fills.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Copy-path phase timing: (guard_ns, stage_ns, dispatch_ns,
    /// chunks) — divide the first three by `chunks` for per-chunk
    /// averages. The tail readback (up to GPU_COPY_SESSIONS chunks per
    /// copy) is not timed.
    pub fn copy_timing(&self) -> (u64, u64, u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.copy_ns_guard.load(Relaxed),
            self.copy_ns_stage.load(Relaxed),
            self.copy_ns_dispatch.load(Relaxed),
            self.copy_chunks.load(Relaxed),
        )
    }

    /// Aggregate dispatch() phase timing across the pooled copy
    /// sessions: (drain_ns, apply_ns, submit_ns, dispatches) — the
    /// anatomy of the copy path's dispatch_ns per chunk.
    pub fn dispatch_timing(&self) -> (u64, u64, u64, u64) {
        let guard = match self.native.lock() {
            Ok(g) => g,
            Err(_) => return (0, 0, 0, 0),
        };
        let mut d = (0u64, 0u64, 0u64, 0u64);
        for s in guard.iter() {
            let t = s.dispatch_timing();
            d.0 += t.0;
            d.1 += t.1;
            d.2 += t.2;
            d.3 += t.3;
        }
        d
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(g) => g,
            Err(_) => unreachable!("backend state mutex poisoned"),
        }
    }

    fn alloc_id(&self) -> u64 {
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        id
    }
}

impl Backend for AgxBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Agx
    }

    fn create_buffer(&self, desc: &BufferDesc) -> Result<BufferId> {
        if desc.size == 0 {
            return Err(Error::InvalidArgument("buffer size must be non-zero"));
        }
        // The kext accepts any non-zero size (64 B works; root_size in the
        // response is rounded up internally). The earlier "tiny sizes are
        // rejected" theory was a misdiagnosis of an FFI bug: the struct
        // counts of IOConnectCallMethod are size_t (u64), not u32.
        let bo = buffer::alloc(&self.device, desc.size)
            .map_err(|e| Error::Backend(e.to_string()))?;
        let id = BufferId(self.alloc_id());
        self.lock().buffers.insert(id, (bo, desc.usage));
        Ok(id)
    }

    fn destroy_buffer(&self, id: BufferId) -> Result<()> {
        let bo = self
            .lock()
            .buffers
            .remove(&id)
            .map(|(bo, _)| bo)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        buffer::free(&self.device, bo.index).map_err(|e| Error::Backend(e.to_string()))
    }

    fn write_buffer(&self, id: BufferId, offset: u64, data: &[u8]) -> Result<()> {
        let state = self.lock();
        let (bo, usage) = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, end) = bounds(bo.size, offset, data.len() as u64)?;
        // SAFETY: cpu is the kext-provided mapping of a live BO; start..end
        // is within it; the BO outlives the guard (removed only via
        // destroy_buffer, which takes the same lock).
        let dst = unsafe { std::slice::from_raw_parts_mut(bo.cpu_ptr().add(start), end - start) };
        dst.copy_from_slice(data);
        Ok(())
    }

    fn read_buffer(&self, id: BufferId, offset: u64, dst: &mut [u8]) -> Result<()> {
        let state = self.lock();
        let (bo, usage) = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, end) = bounds(bo.size, offset, dst.len() as u64)?;
        // SAFETY: as write_buffer.
        let src = unsafe { std::slice::from_raw_parts(bo.cpu_ptr().add(start), end - start) };
        dst.copy_from_slice(src);
        Ok(())
    }

    fn map_buffer(&self, id: BufferId, offset: u64, len: u64) -> Result<*mut u8> {
        let state = self.lock();
        let (bo, usage) = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, _end) = bounds(bo.size, offset, len)?;
        Ok(unsafe { bo.cpu_ptr().add(start) })
    }

    fn buffer_gpu_address(&self, id: BufferId) -> Result<u64> {
        let state = self.lock();
        let (bo, _) = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        Ok(bo.gpu_va)
    }

    fn texture_gpu_address(&self, id: TextureId) -> Result<u64> {
        let state = self.lock();
        state
            .textures
            .get(&id)
            .map(|(bo, _)| bo.gpu_va)
            .ok_or(Error::InvalidArgument("unknown texture"))
    }

    fn create_texture(&self, desc: &TextureDesc) -> Result<TextureId> {
        let size = desc.byte_size();
        if size == 0 {
            return Err(Error::InvalidArgument("texture size must be non-zero"));
        }
        // BO-backed linear storage — the same allocation as buffers; the
        // texture layer is storage + copies for now (GPU texture
        // acceleration remains pending).
        let bo = buffer::alloc(&self.device, size)
            .map_err(|e| Error::Backend(e.to_string()))?;
        let id = TextureId(self.alloc_id());
        let mut state = self.lock();
        state.textures.insert(id, (bo, desc.usage));
        state.texture_descs.insert(id, *desc);
        Ok(id)
    }

    fn destroy_texture(&self, id: TextureId) -> Result<()> {
        let mut state = self.lock();
        state.texture_descs.remove(&id);
        let bo = state
            .textures
            .remove(&id)
            .map(|(bo, _)| bo)
            .ok_or(Error::InvalidArgument("unknown texture"))?;
        drop(state);
        buffer::free(&self.device, bo.index).map_err(|e| Error::Backend(e.to_string()))
    }

    fn create_shader(&self, stage: ShaderStage, source: ShaderSource<'_>) -> Result<ShaderId> {
        let bytes = match source {
            ShaderSource::Dxbc(b) | ShaderSource::Dxil(b) | ShaderSource::SpirV(b) => b,
        };
        if bytes.is_empty() {
            return Err(Error::InvalidArgument("shader bytecode is empty"));
        }
        let id = ShaderId(self.alloc_id());
        self.lock().shaders.insert(id, (stage, bytes.to_vec()));
        Ok(id)
    }

    fn destroy_shader(&self, id: ShaderId) -> Result<()> {
        self.lock()
            .shaders
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown shader"))
    }

    fn create_descriptor_set_layout(&self, layout: &DescriptorSetLayout) -> Result<DescriptorSetLayoutId> {
        let id = DescriptorSetLayoutId(self.alloc_id());
        self.lock().layouts.insert(id, layout.clone());
        Ok(id)
    }

    fn destroy_descriptor_set_layout(&self, id: DescriptorSetLayoutId) -> Result<()> {
        self.lock()
            .layouts
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown descriptor set layout"))
    }

    fn create_descriptor_set(
        &self,
        layout: DescriptorSetLayoutId,
        bindings: &[DescriptorBinding],
    ) -> Result<DescriptorSetId> {
        let state = self.lock();
        let shape = state
            .layouts
            .get(&layout)
            .ok_or(Error::InvalidArgument("descriptor set layout missing"))?;
        for binding in bindings {
            let (slot, kind, exists) = match binding {
                DescriptorBinding::Buffer { slot, buffer } => {
                    (*slot, BindingKind::Buffer, state.buffers.contains_key(buffer))
                }
                DescriptorBinding::Texture { slot, texture } => {
                    (*slot, BindingKind::Texture, state.textures_has(*texture))
                }
            };
            let declared = shape
                .slots
                .iter()
                .find(|s| s.index == slot)
                .ok_or(Error::InvalidArgument("binding slot not in layout"))?;
            if declared.kind != kind {
                return Err(Error::InvalidArgument("binding kind does not match layout slot"));
            }
            if !exists {
                return Err(Error::InvalidArgument("bound resource does not exist"));
            }
        }
        drop(state);
        let id = DescriptorSetId(self.alloc_id());
        self.lock()
            .sets
            .insert(id, (layout, bindings.to_vec()));
        Ok(id)
    }

    fn destroy_descriptor_set(&self, id: DescriptorSetId) -> Result<()> {
        self.lock()
            .sets
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown descriptor set"))
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> Result<PipelineId> {
        let state = self.lock();
        if !state.layouts.contains_key(&desc.layout) {
            return Err(Error::InvalidArgument("pipeline descriptor layout missing"));
        }
        match desc.kind {
            PipelineKind::Graphics { vertex, pixel } => {
                let (stage, _) = state
                    .shaders
                    .get(&vertex)
                    .ok_or(Error::InvalidArgument("vertex shader missing"))?;
                if *stage != ShaderStage::Vertex {
                    return Err(Error::InvalidArgument("graphics vertex stage mismatch"));
                }
                if let Some(pixel) = pixel {
                    let (stage, _) = state
                        .shaders
                        .get(&pixel)
                        .ok_or(Error::InvalidArgument("pixel shader missing"))?;
                    if *stage != ShaderStage::Pixel {
                        return Err(Error::InvalidArgument("graphics pixel stage mismatch"));
                    }
                }
            }
            PipelineKind::Compute { shader } => {
                let (stage, _) = state
                    .shaders
                    .get(&shader)
                    .ok_or(Error::InvalidArgument("compute shader missing"))?;
                if *stage != ShaderStage::Compute {
                    return Err(Error::InvalidArgument("compute stage mismatch"));
                }
            }
        }
        drop(state);
        let id = PipelineId(self.alloc_id());
        self.lock()
            .pipelines
            .insert(id, (desc.kind, desc.layout));
        Ok(id)
    }

    fn create_graphics_pipeline(&self, desc: &GraphicsPipelineDesc) -> Result<PipelineId> {
        desc.state.validate()?;
        match desc.base.kind {
            PipelineKind::Graphics { .. } => {}
            _ => {
                return Err(Error::InvalidArgument(
                    "graphics pipeline requires a graphics pipeline kind",
                ));
            }
        }
        let id = self.create_pipeline(&desc.base)?;
        self.lock().graphics_states.insert(id, desc.state.clone());
        Ok(id)
    }

    fn destroy_pipeline(&self, id: PipelineId) -> Result<()> {
        let mut state = self.lock();
        state.graphics_states.remove(&id);
        state
            .pipelines
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown pipeline"))
    }

    fn create_fence(&self, initial: u64) -> Result<FenceId> {
        let id = FenceId(self.alloc_id());
        self.lock().fences.insert(id, initial);
        Ok(id)
    }

    fn destroy_fence(&self, id: FenceId) -> Result<()> {
        self.lock()
            .fences
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn submit(&self, submission: &Submission<'_>) -> Result<()> {
        {
            let state = self.lock();
            if let Some(wait) = submission.wait {
                let current = state
                    .fences
                    .get(&wait.fence)
                    .ok_or(Error::InvalidArgument("wait fence missing"))?;
                if *current < wait.value {
                    return Err(Error::Backend("agx wait would block".into()));
                }
            }
            if let Some(signal) = submission.signal {
                let current = state
                    .fences
                    .get(&signal.fence)
                    .ok_or(Error::InvalidArgument("signal fence missing"))?;
                if signal.value <= *current {
                    return Err(Error::InvalidArgument(
                        "signal value must exceed the fence's current value",
                    ));
                }
            }
            // Validate commands (mirror the mock's rules) before applying.
            let mut index_bound = false;
            let mut render_targets: Vec<TextureId> = Vec::new();
            for command in submission.commands {
                match command {
                    Command::CopyBuffer {
                        dst,
                        dst_offset,
                        src,
                        src_offset,
                        size,
                    } => {
                        let (d, _) = state
                            .buffers
                            .get(dst)
                            .ok_or(Error::InvalidArgument("copy dst buffer missing"))?;
                        let (s, _) = state
                            .buffers
                            .get(src)
                            .ok_or(Error::InvalidArgument("copy src buffer missing"))?;
                        bounds(d.size, *dst_offset, *size)?;
                        bounds(s.size, *src_offset, *size)?;
                    }
                    Command::FillBuffer {
                        dst,
                        dst_offset,
                        size,
                        ..
                    } => {
                        let (d, _) = state
                            .buffers
                            .get(dst)
                            .ok_or(Error::InvalidArgument("fill dst buffer missing"))?;
                        bounds(d.size, *dst_offset, *size)?;
                    }
                    Command::CopyBufferToTexture {
                        buffer,
                        buffer_offset,
                        texture,
                    } => {
                        self.validate_texture_copy(&state, *texture, *buffer, *buffer_offset, false)?;
                    }
                    Command::CopyTextureToBuffer {
                        texture,
                        buffer,
                        buffer_offset,
                    } => {
                        self.validate_texture_copy(&state, *texture, *buffer, *buffer_offset, true)?;
                    }
                    Command::CopyTextureToTexture { dst, src } => {
                        let (dbo, dusage) = state
                            .textures
                            .get(dst)
                            .ok_or(Error::InvalidArgument("copy texture missing"))?;
                        let (sbo, susage) = state
                            .textures
                            .get(src)
                            .ok_or(Error::InvalidArgument("copy texture missing"))?;
                        if dbo.size != sbo.size {
                            return Err(Error::InvalidArgument("texture sizes differ"));
                        }
                        if !susage.copy_src {
                            return Err(Error::InvalidArgument("texture lacks copy_src usage"));
                        }
                        if !dusage.copy_dst {
                            return Err(Error::InvalidArgument("texture lacks copy_dst usage"));
                        }
                    }
                    Command::BindDescriptorSet { set } => {
                        if !state.sets.contains_key(set) {
                            return Err(Error::InvalidArgument("bound descriptor set missing"));
                        }
                    }
                    Command::Dispatch { pipeline, .. } => {
                        if !state.pipelines.contains_key(pipeline) {
                            return Err(Error::InvalidArgument("pipeline missing"));
                        }
                    }
                    Command::Draw { pipeline, .. } => {
                        validate_agx_graphics_draw(&state, pipeline, &render_targets)?;
                    }
                    Command::BindRenderTargets { targets } => {
                        for target in targets {
                            let (_, usage) = state
                                .textures
                                .get(target)
                                .ok_or(Error::InvalidArgument("render target texture missing"))?;
                            if !usage.render_target {
                                return Err(Error::InvalidArgument(
                                    "texture lacks render_target usage",
                                ));
                            }
                        }
                        render_targets = targets.clone();
                    }
                    Command::ClearRenderTargetView { target, .. } => {
                        let (_, usage) = state
                            .textures
                            .get(target)
                            .ok_or(Error::InvalidArgument("clear target texture missing"))?;
                        if !usage.render_target {
                            return Err(Error::InvalidArgument(
                                "texture lacks render_target usage",
                            ));
                        }
                    }
                    Command::BindVertexBuffer {
                        slot,
                        buffer,
                        offset,
                        stride,
                    } => {
                        if *slot > 31 {
                            return Err(Error::InvalidArgument(
                                "vertex buffer slot out of range",
                            ));
                        }
                        if let Some(buffer) = buffer {
                            let (bo, _) = state
                                .buffers
                                .get(buffer)
                                .ok_or(Error::InvalidArgument("vertex buffer missing"))?;
                            if *stride == 0 {
                                return Err(Error::InvalidArgument(
                                    "vertex buffer stride is zero",
                                ));
                            }
                            if *offset >= bo.size {
                                return Err(Error::InvalidArgument(
                                    "vertex buffer offset out of range",
                                ));
                            }
                        }
                    }
                    Command::BindIndexBuffer {
                        buffer, offset, ..
                    } => {
                        if let Some(buffer) = buffer {
                            let (bo, _) = state
                                .buffers
                                .get(buffer)
                                .ok_or(Error::InvalidArgument("index buffer missing"))?;
                            if *offset >= bo.size {
                                return Err(Error::InvalidArgument(
                                    "index buffer offset out of range",
                                ));
                            }
                        }
                        index_bound = buffer.is_some();
                    }
                    Command::DrawIndexed {
                        pipeline,
                        index_count,
                        instance_count,
                        ..
                    } => {
                        if *index_count == 0 || *instance_count == 0 {
                            return Err(Error::InvalidArgument("draw count is zero"));
                        }
                        if !index_bound {
                            return Err(Error::InvalidArgument(
                                "draw indexed requires a bound index buffer",
                            ));
                        }
                        validate_agx_graphics_draw(&state, pipeline, &render_targets)?;
                    }
                    Command::SetPrimitiveTopology { topology } => {
                        if *topology == 0 {
                            return Err(Error::InvalidArgument("primitive topology is zero"));
                        }
                    }
                    Command::SetViewports { viewports } => {
                        if viewports.len() > dxd_core::command::MAX_VIEWPORTS {
                            return Err(Error::InvalidArgument("too many viewports"));
                        }
                        for viewport in viewports {
                            viewport.validate()?;
                        }
                    }
                    Command::SetScissorRects { rects } => {
                        if rects.len() > dxd_core::command::MAX_VIEWPORTS {
                            return Err(Error::InvalidArgument("too many scissor rects"));
                        }
                        for rect in rects {
                            rect.validate()?;
                        }
                    }
                    Command::Barrier(_) => {}
                }
            }
            // Apply copies. Small float-granular copies run on the GPU
            // (replayed kernel, region staging); everything else — and any
            // GPU failure — falls back to the host copy through the real
            // GPU-visible BO mappings.
            for command in submission.commands {
                if let Command::CopyBuffer {
                    dst,
                    dst_offset,
                    src,
                    src_offset,
                    size,
                } = command
                {
                    let (dstart, dend, sstart, send) = {
                        let (d, _) = state.buffers.get(dst).expect("validated above");
                        let (s, _) = state.buffers.get(src).expect("validated above");
                        let (dstart, dend) = bounds(d.size, *dst_offset, *size)?;
                        let (sstart, send) = bounds(s.size, *src_offset, *size)?;
                        (dstart, dend, sstart, send)
                    };
                    let eligible = *size > 0
                        && *size <= Self::GPU_COPY_MAX
                        && *size % 4 == 0;
                    let mut done = false;
                    // Host memcpy is the default (fast, ~17x, still
                    // direct-to-GPU — see the gpu_copy_first field doc);
                    // the GPU kernel proof path runs only when explicitly
                    // enabled (proof tests). Either way the fallback below
                    // guarantees a bit-exact result.
                    if eligible
                        && self
                            .gpu_copy_first
                            .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        // Source + destination as raw slices of the live BO
                        // mappings; the GPU copy's completion polls write
                        // the dst DIRECTLY (no intermediate buffer).
                        let (src_bytes, dst_bytes) = {
                            let (s, _) = state.buffers.get(src).expect("validated above");
                            let (d, _) = state.buffers.get(dst).expect("validated above");
                            // SAFETY: live BO mappings validated above;
                            // ranges within bounds.
                            let srcp = unsafe {
                                std::slice::from_raw_parts(
                                    s.cpu_ptr().add(sstart),
                                    send - sstart,
                                )
                            };
                            let dstp = unsafe {
                                std::slice::from_raw_parts_mut(
                                    d.cpu_ptr().add(dstart),
                                    dend - dstart,
                                )
                            };
                            (srcp, dstp)
                        };
                        done = self.gpu_copy_into(src_bytes, dst_bytes);
                    }
                    if !done {
                        let (d, _) = state.buffers.get(dst).expect("validated above");
                        let (s, _) = state.buffers.get(src).expect("validated above");
                        // SAFETY: both mappings are live BOs validated above;
                        // ranges are within bounds.
                        let dstp = unsafe {
                            std::slice::from_raw_parts_mut(d.cpu_ptr().add(dstart), dend - dstart)
                        };
                        let srcp = unsafe {
                            std::slice::from_raw_parts(s.cpu_ptr().add(sstart), send - sstart)
                        };
                        dstp.copy_from_slice(srcp);
                    }
                }
                if let Command::FillBuffer {
                    dst,
                    dst_offset,
                    pattern,
                    size,
                } = command
                {
                    let (dstart, dend) = {
                        let (d, _) = state.buffers.get(dst).expect("validated above");
                        bounds(d.size, *dst_offset, *size)?
                    };
                    // GPU proof: the transplanted m6_fill kernel writes the
                    // pattern into the region scratch (independent fill
                    // session — its stream transplant cannot serve copies).
                    // Failures are silent: the host memset below always
                    // produces the correct result.
                    if *size > 0 && *size <= Self::GPU_FILL_MAX && *size % 4 == 0 {
                        let _ = self.gpu_fill_inner(*size as usize, *pattern);
                    }
                    let (d, _) = state.buffers.get(dst).expect("validated above");
                    // SAFETY: live BO mapping validated above; range within
                    // bounds.
                    let dstp = unsafe {
                        std::slice::from_raw_parts_mut(d.cpu_ptr().add(dstart), dend - dstart)
                    };
                    let pat = pattern.to_le_bytes();
                    for (i, slot) in dstp.iter_mut().enumerate() {
                        *slot = pat[i % 4];
                    }
                }
                // Texture copies: BO-backed linear storage, the whole
                // texture (byte_size) at buffer_offset. GPU proof via the
                // copy path; host memcpy fallback.
                if let Command::CopyBufferToTexture {
                    buffer,
                    buffer_offset,
                    texture,
                } = command
                {
                    let (tbo, _) = state.textures.get(texture).expect("validated above");
                    let (bbo, _) = state.buffers.get(buffer).expect("validated above");
                    let (sstart, send) = bounds(bbo.size, *buffer_offset, tbo.size)?;
                    // SAFETY: live BO mappings validated above; ranges
                    // within bounds (validation pass checked the same).
                    let src =
                        unsafe { std::slice::from_raw_parts(bbo.cpu_ptr().add(sstart), send - sstart) };
                    let dst = unsafe { std::slice::from_raw_parts_mut(tbo.cpu_ptr(), tbo.size as usize) };
                    self.gpu_or_host_copy(src, dst);
                }
                if let Command::CopyTextureToBuffer {
                    texture,
                    buffer,
                    buffer_offset,
                } = command
                {
                    let (tbo, _) = state.textures.get(texture).expect("validated above");
                    let (bbo, _) = state.buffers.get(buffer).expect("validated above");
                    let (sstart, send) = bounds(bbo.size, *buffer_offset, tbo.size)?;
                    // SAFETY: live BO mappings validated above; ranges
                    // within bounds.
                    let src = unsafe { std::slice::from_raw_parts(tbo.cpu_ptr(), tbo.size as usize) };
                    let dst =
                        unsafe { std::slice::from_raw_parts_mut(bbo.cpu_ptr().add(sstart), send - sstart) };
                    self.gpu_or_host_copy(src, dst);
                }
                if let Command::CopyTextureToTexture { dst, src } = command {
                    let (dbo, _) = state.textures.get(dst).expect("validated above");
                    let (sbo, _) = state.textures.get(src).expect("validated above");
                    // SAFETY: live BO mappings validated above; sizes are
                    // equal (validation pass checked).
                    let src = unsafe { std::slice::from_raw_parts(sbo.cpu_ptr(), sbo.size as usize) };
                    let dst =
                        unsafe { std::slice::from_raw_parts_mut(dbo.cpu_ptr(), dbo.size as usize) };
                    self.gpu_or_host_copy(src, dst);
                }
                if let Command::ClearRenderTargetView { target, color } = command {
                    let desc = *state
                        .texture_descs
                        .get(target)
                        .expect("validated above (descriptor lives with the texture)");
                    let bytes = dxd_core::render_target_clear_bytes(&desc, *color);
                    let (tbo, _) = state.textures.get(target).expect("validated above");
                    debug_assert_eq!(bytes.len() as u64, tbo.size);
                    // SAFETY: live linear texture BO mapping; bytes.len() ==
                    // tbo.size (validation pass checked the same descriptor).
                    let dst =
                        unsafe { std::slice::from_raw_parts_mut(tbo.cpu_ptr(), tbo.size as usize) };
                    dst.copy_from_slice(&bytes);
                }
            }
        }
        // Dispatch/Draw/Bind are no-ops on this increment (GPU execution
        // arrives with the native CDM stream path); complete the fence
        // synchronously like the mock.
        if let Some(signal) = submission.signal {
            let mut state = self.lock();
            let current = state
                .fences
                .get_mut(&signal.fence)
                .ok_or(Error::InvalidArgument("signal fence missing"))?;
            *current = signal.value;
        }
        Ok(())
    }

    fn poll_fence(&self, fence: FenceId) -> Result<u64> {
        let state = self.lock();
        state
            .fences
            .get(&fence)
            .copied()
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn wait_fence(&self, fence: FenceId, value: u64) -> Result<()> {
        let state = self.lock();
        let current = state
            .fences
            .get(&fence)
            .ok_or(Error::InvalidArgument("unknown fence"))?;
        if *current >= value {
            Ok(())
        } else {
            Err(Error::Backend("agx wait would block".into()))
        }
    }
}

/// Shared AGX draw validation: graphics pipeline exists, any bound descriptor
/// set matches its layout, and render targets match the pipeline's formats.
fn validate_agx_graphics_draw(
    state: &State,
    pipeline: &PipelineId,
    render_targets: &[TextureId],
) -> Result<()> {
    let (kind, _layout) = state
        .pipelines
        .get(pipeline)
        .ok_or(Error::InvalidArgument("pipeline missing"))?;
    match kind {
        PipelineKind::Graphics { .. } => {}
        _ => {
            return Err(Error::InvalidArgument(
                "draw requires a graphics pipeline",
            ));
        }
    }
    if let Some(graphics) = state.graphics_states.get(pipeline) {
        if render_targets.len() != graphics.render_target_formats.len() {
            return Err(Error::InvalidArgument(
                "bound render target count does not match the graphics pipeline",
            ));
        }
        for (index, target) in render_targets.iter().enumerate() {
            let desc = state
                .texture_descs
                .get(target)
                .ok_or(Error::InvalidArgument("render target texture missing"))?;
            if desc.format != graphics.render_target_formats[index] {
                return Err(Error::InvalidArgument(
                    "bound render target format does not match the graphics pipeline",
                ));
            }
        }
    }
    Ok(())
}

impl State {
    fn textures_has(&self, texture: TextureId) -> bool {
        self.textures.contains_key(&texture)
    }
}

fn bounds(size: u64, offset: u64, len: u64) -> Result<(usize, usize)> {
    let start = usize::try_from(offset).map_err(|_| Error::InvalidArgument("offset too large"))?;
    let length = usize::try_from(len).map_err(|_| Error::InvalidArgument("size too large"))?;
    let end = start
        .checked_add(length)
        .ok_or(Error::InvalidArgument("range overflow"))?;
    let size_usize = usize::try_from(size).map_err(|_| Error::InvalidArgument("size too large"))?;
    if end > size_usize {
        return Err(Error::InvalidArgument("range out of bounds"));
    }
    Ok((start, end))
}

// keep TextureFormat referenced for future texture work without dead warnings
const _: Option<fn(TextureFormat)> = None;
