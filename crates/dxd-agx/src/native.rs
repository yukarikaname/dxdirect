//! Pure-Rust native AGX execution: the applegpu-captured add-compute as a
//! persistent, re-dispatchable GPU session — dxdirect's own IOKit path, no
//! Metal, no C helper, no translation.
//!
//! [`NativeSession::setup`] opens a fresh user-client connection and replays
//! the captured call sequence (29x sel-0x09 ResourceCreate, 0x07 queue,
//! 0x10 notification, 0x1c activation, 2x 0x0e shmem) with the capture's VA
//! maps applied, restoring resource contents and recording the live
//! addresses + baselines of the four load-bearing resources (region, shader
//! library, CDM launch record, binding table). [`NativeSession::dispatch`]
//! then resets those resources to their baselines, applies dxdirect-authored
//! overrides (input data, binding redirection, launch words, shader bytes),
//! and submits via IOConnectTrap4 in the native format {record_type=2,
//! submit_flags=1, reserved=0, cb0, cb1} + p4=+0x84 — as many times as
//! needed. [`NativeSession::poll_output`] waits for the GPU result.
//!
//! Mechanisms proven on this machine (see NOTES-macos27-G18.md): rids are
//! deterministic per fresh connection; rid = resource_rid + byte offset
//! (binding redirection changes actual GPU behavior); CDM +0x10 = total
//! threads X; shader-library offset 0x6e0 = the arithmetic opcode (0xe5
//! fadd / 0xed fmul / 0xf5 ffma); the region is a 128 KiB GPU scratchpad.
//!
//! [`replay_add`] / [`replay_add_with`] wrap the session for the
//! one-shot replay tests.

use crate::native_ops::{NativeStep, NATIVE_CALLS, NATIVE_MEMS, NATIVE_STEPS, NATIVE_TRAP};
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// The user-client type Metal opens (NATIVE_CLIENT_TYPE in native_replay.c;
/// identical to AGX_SERVICE_TYPE).
const NATIVE_CLIENT_TYPE: u32 = crate::AGX_SERVICE_TYPE;

/// Struct-out buffers are capped at 128 bytes (the C replay's `sout[128]`).
const SOUT_MAX: usize = 128;

#[derive(Debug)]
pub enum NativeError {
    /// No AGX accelerator service matched.
    ServiceNotFound,
    /// The device is not a G18G chip; the captured compute stream is
    /// G18G-only and replaying it here would submit foreign bytes.
    UnsupportedChip(String),
    /// IOServiceOpen / IOConnectCallMethod / trap failure.
    Iokit(&'static str, i32),
    /// A replayed call returned an unexpected kern_return.
    UnexpectedRc {
        index: usize,
        selector: u32,
        got: i32,
        expected: u32,
    },
    /// A captured struct-out is larger than the replay buffer.
    OutTooBig(usize),
    /// The expected-output VA could not be learned (remap miss).
    NoExpectedTarget,
    /// A live resource address needed by a dispatch was never recorded.
    NoResource(&'static str),
    /// posix_memalign failed.
    Alloc,
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServiceNotFound => write!(f, "no AGX accelerator service found"),
            Self::UnsupportedChip(name) => write!(
                f,
                "service {name} is not a G18G chip: captured compute stream replay is G18G-only"
            ),
            Self::Iokit(what, kr) => write!(f, "{what} failed: kern_return {kr:#x}"),
            Self::UnexpectedRc { index, selector, got, expected } => {
                write!(f, "call #{index} sel={selector:#x}: rc={got:#x}, expected {expected:#x}")
            }
            Self::OutTooBig(n) => write!(f, "struct_out_sz {n} exceeds the {SOUT_MAX}-byte buffer"),
            Self::NoExpectedTarget => write!(f, "expected-output VA not learned"),
            Self::NoResource(what) => write!(f, "live {what} resource address not recorded"),
            Self::Alloc => write!(f, "posix_memalign failed"),
        }
    }
}

impl std::error::Error for NativeError {}

pub type Result<T> = std::result::Result<T, NativeError>;

pub(crate) mod sys {
    use super::c_void;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        pub fn IOConnectTrap4(
            connection: u32,
            index: u32,
            p1: usize,
            p2: usize,
            p3: usize,
            p4: usize,
        ) -> i32;
    }

    unsafe extern "C" {
        pub fn posix_memalign(memptr: *mut *mut c_void, align: usize, size: usize) -> i32;
        pub fn free(ptr: *mut c_void);
    }
}

/// Captured->live VA map (port of the replay's AddrMap): exact u64 pairs and
/// range bases with sizes. Lookup order matches the C: exact first, then
/// ranges.
#[derive(Default)]
pub(crate) struct VaMap {
    exact: Vec<(u64, u64)>,
    ranges: Vec<(u64, u64, u64)>, // (old, new, size)
}

impl VaMap {
    pub(crate) fn remap(&self, v: u64) -> u64 {
        for &(old, new) in &self.exact {
            if old == v {
                return new;
            }
        }
        for &(old, new, size) in &self.ranges {
            if v >= old && v < old.wrapping_add(size) {
                return new.wrapping_add(v - old);
            }
        }
        v
    }

    pub(crate) fn add(&mut self, old: u64, new: u64) -> bool {
        if old == 0 || new == 0 {
            return false;
        }
        if self.exact.iter().any(|&(o, _)| o == old) || self.exact.len() >= 512 {
            return false;
        }
        self.exact.push((old, new));
        true
    }

    pub(crate) fn add_range(&mut self, old: u64, new: u64, size: u64) -> bool {
        if old == 0 || new == 0 || size == 0 {
            return false;
        }
        let learned = self.add(old, new);
        if self.ranges.len() < 512
            && !self.ranges.iter().any(|&(o, n, s)| o == old && n == new && s == size)
        {
            self.ranges.push((old, new, size));
        }
        learned
    }
}

/// Remap every 4-aligned u64 in the buffer (the replay's patch_u64_buf).
pub(crate) fn patch(buf: &mut [u8], map: &VaMap) {
    let mut off = 0;
    while off + 8 <= buf.len() {
        let v = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
        let r = map.remap(v);
        if r != v {
            buf[off..off + 8].copy_from_slice(&r.to_le_bytes());
        }
        off += 4;
    }
}

/// The captured a/b/out region resource (m6_add.cap): its slot-0 buffer
/// holds `a` {1,2,3,4}, slot 1 holds `b` {10,20,30,40}, slot 2 the output.
/// Rids are deterministic per fresh connection; the region's own rid is
/// 0x30000 and a slot's rid is region_rid + byte offset (PROVEN on GPU:
/// redirecting slot 1 to 0x31000 made the kernel read region+0x1000).
const REGION_CAPTURED_ADDRESS: u64 = 0x10b5a4000;

/// The captured SECOND region resource (creation #20, 128 KiB, empty —
/// MEM_35 has zero contents). Replay-era, so in the binding domain: its
/// child #21 resolved rid 0x58000 + offset during the capture. If slot
/// redirects to 0x58000-based rids work, the backend gets a second
/// 128 KiB scratch region (256 KiB total).
const REGION20_CAPTURED_ADDRESS: u64 = 0x10b5d8000;
/// Region #20's rid (deterministic per fresh connection; learned from the
/// creation OUT and cross-checked against this constant).
pub const REGION20_RID: u32 = 0x58000;

/// The captured `a`/`b` input floats (region slots 0/1): used to compute
/// expected output when own data or a b override is supplied.
const CAPTURED_A: [f32; 4] = [1.0, 2.0, 3.0, 4.0];
const CAPTURED_B: [f32; 4] = [10.0, 20.0, 30.0, 40.0];

/// The captured shader-library resource (creation #0, 64 KiB at captured VA
/// 0x107ab0000). Located by diffing m6_add.cap against m6_mul.cap: exactly
/// ONE byte differs in the whole 64 KiB — offset 0x6e0, 0xe5 (fadd) vs 0xed
/// (fmul); sub/fma captures added 0xf5 (ffma) and the negate-operand form
/// of 0xe5. Offset 0x6e0 is the arithmetic opcode of the executed kernel.
const SHADER_CAPTURED_ADDRESS: u64 = 0x107ab0000;
/// Offset of the arithmetic opcode within the shader library.
pub const SHADER_ARITH_OFFSET: usize = 0x6e0;
/// The captured add kernel's opcode (fadd on G18G/MacOS 27.3).
pub const SHADER_OPCODE_FADD: u8 = 0xe5;
/// The mul kernel's opcode at the same spot (fmul) — captured, not guessed.
pub const SHADER_OPCODE_FMUL: u8 = 0xed;

/// The m6_copy.cap kernel body at [`SHADER_COPY_PATCH_BASE`] — the add
/// kernel's unit re-encoded by Apple's compiler as a PURE COPY: load a
/// (slot 0), store to slot 1, no arith, no b load. The add and copy
/// captures' libraries differ ONLY in this unit (0x6d4..0x6f2; the unit
/// header 0x6c0..0x6d3 and everything past 0x6f2 are identical), so the
/// transplant is 14 body bytes + 16 zero bytes erasing the add tail.
///
/// Binding layout: the copy program has TWO buffers — a = slot 0,
/// out = slot 1. In add-session dispatches redirect slot 1 to the real
/// out (bind_slots). Proven bit-exact for hostile float patterns
/// (examples/native_copy_kernel.rs): -0.0 keeps its sign, NaN keeps its
/// payload, denormals and ±inf survive — the add kernel's float caveat
/// (0.0 + b corrupts -0.0/NaN) does not apply.
pub const SHADER_COPY_BODY: [u8; 14] = [
    0x68, 0x00, 0xa9, 0x01, 0x04, 0x03, 0x21, 0x28, 0x00, 0x00, 0x01, 0x00, 0x08, 0x04,
];
/// Library offset of the copy body (the add kernel's body diverges here;
/// the shared unit header ends at 0x6d3).
pub const SHADER_COPY_PATCH_BASE: usize = 0x6d4;
/// (offset, len) of the add kernel's tail to erase (0x6e2..0x6f2) so the
/// unit matches the copy capture byte-for-byte through the old terminator.
pub const SHADER_COPY_ERASE: (usize, usize) = (0x6e2, 16);

/// [`DispatchOptions::shader_patches`] that turn the replayed add kernel
/// into the m6_copy copy kernel (out = a, bit-exact for ALL byte patterns
/// at 4-byte granularity).
pub fn shader_copy_patches() -> Vec<(usize, u8)> {
    let mut p = Vec::with_capacity(SHADER_COPY_BODY.len() + SHADER_COPY_ERASE.1);
    for (i, &b) in SHADER_COPY_BODY.iter().enumerate() {
        p.push((SHADER_COPY_PATCH_BASE + i, b));
    }
    for i in 0..SHADER_COPY_ERASE.1 {
        p.push((SHADER_COPY_ERASE.0 + i, 0u8));
    }
    p
}

/// The m6_fill.cap kernel UNIT at library offset 0x680 (114 B): the e1
/// uber-prologue header + declaration + e3 kernel + padding + the
/// `21 01` fill code at 0x6c0 (load value[0] `83 02 08 08`, store out[i]
/// `a9 03 00 01`). The add and fill libraries differ in EXACTLY this one
/// 256B block, so patching it makes the session's library byte-identical
/// to the fill capture's.
///
/// WHY THE WHOLE UNIT: the host reads the a3-format kernel declaration
/// from the CODE region +6 (add's `29 01 00 03 24 ...` at 0x6c6 — the
/// copy transplant worked because its patch started at 0x6d4 and
/// preserved it). The fill unit's declaration lives in its HEADER (e1
/// format, 0x690); patching only the code region leaves the host reading
/// fill's code bytes as a declaration → garbage stores (proven).
///
/// The fill kernel ALSO needs (see NOTES "FILL KERNEL ALIVE"):
///   - CDM word +0x04 = 0x01000040 (the one bit differing between the
///     add/fill CDMs; preserve the full word),
///   - fill's stream #23 image transplanted over add's (command words +
///     uniform-window records + embedded unit; rids/table pointer are
///     identical across captures so it drops in verbatim),
///   - bindings: slot 0 = out (store target), slot 1 = value (4-byte
///     load source).
/// Proven bit-exact (-0.0 preserved) at 4/256/2048/16384 threads
/// (examples/native_fill_kernel.rs).
pub const SHADER_FILL_UNIT: [u8; 114] = [
    0xe1, 0x01, 0x08, 0x00, 0x06, 0x28, 0x00, 0x00, 0x30, 0x00,
    0xe1, 0x03, 0x0a, 0x00, 0x00, 0x20, 0x29, 0x01, 0x00, 0x80,
    0x0c, 0x10, 0x80, 0x00, 0x02, 0x00, 0x00, 0x0f, 0x00, 0x00,
    0x60, 0x00, 0xe3, 0x08, 0x00, 0x10, 0x01, 0x00, 0x08, 0x04,
    0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00,
    0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00, 0x08, 0x00,
    0x08, 0x00, 0x08, 0x00, 0x21, 0x01, 0x20, 0x00, 0x00, 0x00,
    0x83, 0x02, 0x08, 0x08, 0xa9, 0x03, 0x00, 0x01, 0x21, 0x28,
    0x00, 0x00, 0x01, 0x00, 0x08, 0x04, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];
/// Library offset of the fill unit.
pub const SHADER_FILL_UNIT_BASE: usize = 0x680;
/// The fill kernel's CDM launch word: +0x04 = 0x01000040 (add's is
/// 0x01000000 — the single differing bit of 32 KiB; write the FULL word).
pub const CDM_FILL_WORD04: u32 = 0x0100_0040;

/// [`DispatchOptions::shader_patches`] installing the m6_fill kernel unit.
pub fn shader_fill_patches() -> Vec<(usize, u8)> {
    SHADER_FILL_UNIT
        .iter()
        .enumerate()
        .map(|(i, &b)| (SHADER_FILL_UNIT_BASE + i, b))
        .collect()
}

/// Binding-table entry signature: the first u64 {0x100<<32 | 0x30000} is
/// slot 0's entry (the region's slot-0 rid). Entries are 8 bytes apart.
const BIND_SIG_LO: u64 = 0x30000;
const BIND_SIG_HI: u64 = 0x100;
/// Binding entries snapshotted per dispatch (enough for the add kernel's
/// three slots plus headroom).
const BIND_ENTRIES: usize = 16;

/// The CDM launch-record signature (+0x0c == 0x40000001, +0x28 ==
/// 0x60000160): identifies the command resource among the restored memory
/// ops.
fn is_cdm_record(data: &[u8]) -> bool {
    data.len() >= 0x30
        && u32::from_le_bytes(data[0x0c..0x10].try_into().unwrap()) == 0x40000001
        && u32::from_le_bytes(data[0x28..0x2c].try_into().unwrap()) == 0x60000160
}

/// Per-dispatch dxdirect overrides. Every dispatch resets the four
/// load-bearing resources to their setup-time baselines first, so these
/// options fully determine what the GPU sees — no state leaks between
/// dispatches.
#[derive(Default)]
pub struct DispatchOptions {
    /// Write these floats into the region's slot-0 (`a`) buffer.
    pub own_a: Option<[f32; 4]>,
    /// Overwrite the region's slot-1 (`b`) floats. With b = 0 the add
    /// kernel becomes a GPU COPY (out = a + 0 = a).
    pub region_b: Option<[f32; 4]>,
    /// Write floats at (offset, values) anywhere in the 128 KiB region.
    pub region_writes: Vec<(usize, [f32; 4])>,
    /// Write raw bytes at (offset, data) anywhere in the region — for
    /// byte-granular staging (the backend's copy path).
    pub region_raw_writes: Vec<(usize, Vec<u8>)>,
    /// Binding redirection: (slot, rid) rewrites the low u32 of the
    /// binding-table entry (size word preserved). rid = resource_rid +
    /// byte offset (e.g. (1, 0x31000) points `b` at region+0x1000).
    pub bind_slots: Vec<(u32, u32)>,
    /// dxdirect-authored u32 launch words on the CDM record — e.g.
    /// (0x10, 2) sets total-threads X to 2 (proven linear).
    pub cdm_patches: Vec<(u32, u32)>,
    /// dxdirect-authored shader-library bytes — e.g. (SHADER_ARITH_OFFSET,
    /// SHADER_OPCODE_FMUL) turns the add kernel into a multiply.
    pub shader_patches: Vec<(usize, u8)>,
    /// Skip the per-dispatch baseline restores (region/shader/cdm/bind
    /// memcpys — ~224 KiB per dispatch). SAFE when every dispatch
    /// re-applies idempotent patches and never reads state the restore
    /// would reset: the pipelined copy path qualifies (its bind slots,
    /// CDM thread word and shader unit are rewritten identically every
    /// dispatch, and region #2 is unused). Saves ~10-20 us/dispatch —
    /// the copy path's submit floor.
    pub skip_restore: bool,
}

/// Tuning knobs for the one-shot [`replay_add_with`] wrapper.
#[derive(Default)]
pub struct ReplayOptions {
    /// See [`DispatchOptions::own_a`].
    pub own_a: Option<[f32; 4]>,
    /// See [`DispatchOptions::cdm_patches`].
    pub cdm_patches: Vec<(u32, u32)>,
    /// See [`DispatchOptions::shader_patches`].
    pub shader_patches: Vec<(usize, u8)>,
    /// See [`DispatchOptions::region_b`].
    pub region_b: Option<[f32; 4]>,
    /// See [`DispatchOptions::region_writes`].
    pub region_writes: Vec<(usize, [f32; 4])>,
    /// See [`DispatchOptions::bind_slots`].
    pub bind_slots: Vec<(u32, u32)>,
    /// Replace the capture's expected output bytes (for patched runs whose
    /// output no longer matches the captured image).
    pub expected_override: Option<Vec<u8>>,
}

/// What a replay run produced, for tests and diagnostics.
#[derive(Debug)]
pub struct ReplayReport {
    /// IOKit calls replayed successfully.
    pub calls: usize,
    /// Resource contents written (kind-1 memory ops).
    pub mem_writes: usize,
    /// The queue id learned from the 0x07 response.
    pub queue_id: u64,
    /// Bytes the GPU was expected to produce (from the capture image).
    pub expected: Vec<u8>,
    /// Bytes the GPU actually produced (polled from the live output VA).
    pub actual: Vec<u8>,
    /// expected == actual within the timeout.
    pub passed: bool,
}

/// A persistent native AGX session: one connection, one queue, many
/// dispatches. Setup replays the captured call sequence and memory image
/// once; each dispatch resets the load-bearing resources, applies
/// dxdirect overrides and submits via trap0.
pub struct NativeSession {
    conn: crate::ffi::MachPort,
    service: crate::ffi::IoObject,
    queue_id: u64,
    trace: bool,
    /// The learned VA maps (kept for clone_creation probes).
    map: VaMap,
    // Live addresses of the load-bearing resources.
    region_live: u64,
    shader_live: u64,
    cdm_live: u64,
    bind_live: u64,
    expected_target: u64,
    // The second captured region (creation #20): live CPU address, rid,
    // and size — a second 128 KiB scratch region in the binding domain.
    region20_live: u64,
    region20_rid: u32,
    region20_size: usize,
    // The notification data queue (0x10 CREATE_NOTIFICATION_QUEUE): live
    // shared-memory address, queue id, and OUR notification port. The kext
    // posts a completion entry per job; without a port and without
    // draining the ring, jobs stall after ~24 completions (measured:
    // dispatch_stress). drain_notifications() + the port fix it.
    notif_live: u64,
    notif_id: u32,
    notif_port: crate::ffi::MachPort,
    // Creations inserted mid-replay (the binding-domain probe).
    inserted: Vec<InsertedRegion>,
    /// Live rid per creation call (index = NATIVE_CALLS position; 0 when
    /// the call is not a creation or its rid could not be read). The
    /// binding-domain identity — captured rids are NATIVE_CALLS[i].cap0's
    /// low word; rids are deterministic per connection, but an inserted
    /// creation shifts every later creation's rid, and probes that relink
    /// stream-embedded references need the live values.
    live_rids: Vec<u32>,
    /// (captured VA, live VA, length) of every restored kind-1 memory op —
    /// the CPU-writable resource images, for post-setup content patches.
    mem_targets: Vec<(u64, u64, usize)>,
    // Baselines restored before every dispatch.
    region_base: Vec<u8>,
    /// Actual region size (from the creation OUT's range field; grows when
    /// a setup patch enlarges the creation desc's size field).
    region_size: usize,
    shader_base: Vec<u8>,
    cdm_base: Vec<u8>,
    bind_base: Vec<u64>,
    /// Base VA of the restored binding-table resource image (the memory op
    /// whose image carries the bind signature). bind_live points INTO it at
    /// bind_sig_off; install_authored_table copies the whole image.
    table_live: u64,
    table_len: usize,
    bind_sig_off: usize,
    /// When non-zero, the VA of the entry array the CONTENT REFERENCES
    /// resolve to (set by [`install_authored_table`](Self::install_authored_table)
    /// — the table image lives in an inserted region and the six references
    /// were relinked to it). Dispatch's bind_slots then target THIS array
    /// instead of bind_live (which, in an insertion session, is the
    /// displaced table no reference reaches).
    bind_ref_live: u64,
    /// dispatch() phase timing (always on; Relaxed atomics): accumulated
    /// nanoseconds in notification drain, baseline-restore + override
    /// application, and the trap0 submit (posix_memalign + IOConnectTrap4
    /// + free), plus the dispatch count. See [`dispatch_timing`](Self::dispatch_timing).
    disp_ns_drain: std::sync::atomic::AtomicU64,
    disp_ns_apply: std::sync::atomic::AtomicU64,
    disp_ns_submit: std::sync::atomic::AtomicU64,
    disp_count: std::sync::atomic::AtomicU64,
    /// Notifications drained (completion accounting — one per finished
    /// dispatch if the kext's per-job semantics hold).
    notif_drained: std::sync::atomic::AtomicU64,
    setup_calls: usize,
    setup_mem_writes: usize,
}

/// A struct-in patch applied to a captured call during setup:
/// (call index, byte offset, replacement bytes). Used to probe kext
/// semantics on the live replay (e.g. growing the region resource via
/// its creation desc's size field).
#[derive(Clone)]
pub struct DescPatch {
    pub call: usize,
    pub offset: usize,
    pub data: Vec<u8>,
}

/// A creation INSERTED into the replay at a step boundary. Motivation
/// (NOTES, "creation CONTEXT decides the binding domain"): only
/// setup-context creations register in the kext's binding domain —
/// post-setup clones get fresh rids that resolve to nothing at dispatch.
/// An insertion issued mid-replay (while the kext is still in the
/// setup context) should therefore be bindable, giving the backend a
/// path to fresh large resources.
#[derive(Clone)]
pub struct InsertRegion {
    /// Insert AFTER this NATIVE_STEPS index (0-based). Pick a point after
    /// the binding-table rids' own creations (steps 0..=8: creations
    /// #0-#5) so the captured binding table stays valid.
    pub after_step: usize,
    /// The captured creation to clone (NATIVE_CALLS index; region = 2).
    pub clone_call: usize,
    /// (offset, bytes) patches applied to the clone's remapped struct-in.
    pub patches: Vec<(usize, Vec<u8>)>,
}

/// What an inserted creation returned (learned from its OUT).
#[derive(Debug, Clone)]
pub struct InsertedRegion {
    /// The kext rid handle (OUT+0 low word) — the binding-domain identity.
    pub rid: u32,
    /// The live CPU/GPU address (OUT+8).
    pub va: u64,
    /// The allocated range size (OUT+0x28).
    pub size: usize,
    /// OUT+0x30 / OUT+0x38 object tokens — the family signal: replay-era
    /// creations come from the 0x26c693xx-0x27c693xx / 0x95b5x counters,
    /// late ones from different ranges (NOTES: creation CONTEXT decides
    /// the binding domain).
    pub token30: u64,
    pub token38: u64,
}

impl NativeSession {
    /// Open a fresh connection and replay the captured setup. The Trap step
    /// of the capture is skipped — submits happen in [`dispatch`](Self::dispatch).
    pub fn setup(trace: bool) -> Result<Self> {
        Self::setup_with_insertions(trace, &[], &[])
    }

    /// Like [`setup`](Self::setup), with dxdirect-authored struct-in patches
    /// applied to the captured calls before they are issued.
    pub fn setup_patched(trace: bool, patches: &[DescPatch]) -> Result<Self> {
        Self::setup_with_insertions(trace, patches, &[])
    }

    /// Like [`setup_patched`](Self::setup_patched), plus creations inserted
    /// at step boundaries (the binding-domain probe).
    pub fn setup_with_insertions(
        trace: bool,
        patches: &[DescPatch],
        insertions: &[InsertRegion],
    ) -> Result<Self> {
        let opened = match crate::open_g18g_capture_agx(NATIVE_CLIENT_TYPE) {
            Ok(opened) => opened,
            Err(crate::OpenAgxError::NoService) => return Err(NativeError::ServiceNotFound),
            Err(crate::OpenAgxError::UnsupportedChip(name)) => {
                return Err(NativeError::UnsupportedChip(name));
            }
        };
        let (service, conn) = (opened.service, opened.conn);

        match Self::setup_on(conn, trace, patches, insertions) {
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

    fn setup_on(
        conn: crate::ffi::MachPort,
        trace: bool,
        patches: &[DescPatch],
        insertions: &[InsertRegion],
    ) -> Result<Self> {
        let mut map = VaMap::default();
        let mut session = Self {
            conn,
            service: 0,
            queue_id: 1,
            trace,
            map: VaMap::default(),
            region_live: 0,
            shader_live: 0,
            cdm_live: 0,
            bind_live: 0,
            expected_target: 0,
            region20_live: 0,
            region20_rid: 0,
            region20_size: 0,
            notif_live: 0,
            notif_id: 0,
            live_rids: vec![0; NATIVE_CALLS.len()],
            mem_targets: Vec::new(),
            notif_port: 0,
            inserted: Vec::new(),
            region_base: Vec::new(),
            region_size: 0,
            shader_base: Vec::new(),
            cdm_base: Vec::new(),
            bind_base: Vec::new(),
            table_live: 0,
            table_len: 0,
            bind_sig_off: 0,
            bind_ref_live: 0,
            disp_ns_drain: std::sync::atomic::AtomicU64::new(0),
            disp_ns_apply: std::sync::atomic::AtomicU64::new(0),
            disp_ns_submit: std::sync::atomic::AtomicU64::new(0),
            disp_count: std::sync::atomic::AtomicU64::new(0),
            notif_drained: std::sync::atomic::AtomicU64::new(0),
            setup_calls: 0,
            setup_mem_writes: 0,
        };

        for (step_index, step) in NATIVE_STEPS.iter().enumerate() {
            match *step {
                NativeStep::Call(i) => session.replay_call(i, &mut map, patches)?,
                NativeStep::Mem(i) => session.replay_mem(&NATIVE_MEMS[i], &map)?,
                // The capture orders the expected-output mem op AFTER the
                // trap (it is the post-execution image); submits happen in
                // dispatch(), so skip the trap and keep consuming steps.
                NativeStep::Trap => {}
            }
            // Inserted creations fire AFTER the step at their boundary —
            // while the kext is still replaying setup (the binding-domain
            // context; post-setup clones are not bindable).
            for ins in insertions.iter().filter(|ins| ins.after_step == step_index) {
                let mut sin = session.remapped_sin(ins.clone_call);
                for (off, data) in ins.patches.iter() {
                    if off + data.len() <= sin.len() {
                        sin[*off..*off + data.len()].copy_from_slice(data);
                    }
                }
                let out = session.call_sin(NATIVE_CALLS[ins.clone_call].selector, &sin, 88)?;
                if out.len() < 0x40 {
                    return Err(NativeError::OutTooBig(out.len()));
                }
                let rid = (u64::from_le_bytes(out[0..8].try_into().unwrap()) & 0xFFFF_FFFF) as u32;
                let va = u64::from_le_bytes(out[8..16].try_into().unwrap());
                let size = u64::from_le_bytes(out[0x28..0x30].try_into().unwrap()) as usize;
                let token30 = u64::from_le_bytes(out[0x30..0x38].try_into().unwrap());
                let token38 = u64::from_le_bytes(out[0x38..0x40].try_into().unwrap());
                if trace {
                    eprintln!(
                        "native: inserted region after step {step_index}: rid={rid:#x} va={va:#x} size={size:#x} tokens={token30:#x}/{token38:#x}"
                    );
                }
                session
                    .inserted
                    .push(InsertedRegion { rid, va, size, token30, token38 });
            }
        }
        if session.expected_target == 0 {
            return Err(NativeError::NoExpectedTarget);
        }
        session.map = map;

        // Register OUR notification port against the queue id (the C
        // bring-up does this right after CREATE_NOTIFICATION_QUEUE). The
        // captured replay never does: the kext has no port to signal on
        // job completion, and after ~24 completions the job pipeline
        // stalls (measured: dispatch_stress chunk 24). The port right is
        // kept for the session's lifetime (process exit reclaims it, same
        // as the C code).
        if session.notif_live != 0 {
            // SAFETY: the port allocator returns a fresh send right;
            // 0 is a live connection owned by this session.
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
                            "native: notification port {port:#x} registered (id {})",
                            session.notif_id
                        );
                    }
                } else if trace {
                    eprintln!("native: IOConnectSetNotificationPort failed: {kr:#x}");
                }
            }
        }
        Ok(session)
    }

    /// The struct-in of captured call `index`, remapped through the
    /// session's learned VA maps (what the live connection would see).
    pub fn remapped_sin(&self, index: usize) -> Vec<u8> {
        match NATIVE_CALLS[index].sin {
            Some(b) => {
                let mut v = b.to_vec();
                patch(&mut v, &self.map);
                v
            }
            None => Vec::new(),
        }
    }

    /// Issue an arbitrary struct-in on the live connection with the same
    /// scalar/out convention as the replayed calls (scalars-out NULL).
    pub fn call_sin(&self, selector: u32, sin: &[u8], sout_sz: usize) -> Result<Vec<u8>> {
        if sout_sz > SOUT_MAX {
            return Err(NativeError::OutTooBig(sout_sz));
        }
        let mut sout = vec![0u8; SOUT_MAX];
        let mut out_sz: usize = sout_sz;
        let kr = unsafe {
            crate::ffi::IOConnectCallMethod(
                self.conn,
                selector,
                std::ptr::null(),
                0,
                if sin.is_empty() {
                    std::ptr::null()
                } else {
                    sin.as_ptr().cast::<c_void>()
                },
                sin.len(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                if sout_sz > 0 {
                    sout.as_mut_ptr().cast::<c_void>()
                } else {
                    std::ptr::null_mut()
                },
                if sout_sz > 0 { &mut out_sz } else { std::ptr::null_mut() },
            )
        };
        if kr != 0 {
            return Err(NativeError::Iokit("call_sin", kr));
        }
        sout.truncate(out_sz);
        Ok(sout)
    }

    /// Issue a clone of captured call `index` (its struct-in remapped
    /// through the session's learned VA maps) on the live connection and
    /// return the raw struct-out. Probes kext resource-creation semantics
    /// (fresh rids? CPU-writable VAs?) without disturbing the replayed
    /// state — used by the own-resource experiments.
    pub fn clone_creation(&self, index: usize) -> Result<Vec<u8>> {
        let call = &NATIVE_CALLS[index];
        let sin = self.remapped_sin(index);
        let scalars = call.scalars;
        if call.sout_sz as usize > SOUT_MAX {
            return Err(NativeError::OutTooBig(call.sout_sz as usize));
        }
        let mut sout = vec![0u8; SOUT_MAX];
        let mut sout_sz: usize = call.sout_sz as usize;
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
        sout.truncate(sout_sz);
        Ok(sout)
    }

    fn replay_call(
        &mut self,
        index: usize,
        map: &mut VaMap,
        patches: &[DescPatch],
    ) -> Result<()> {
        let call = &NATIVE_CALLS[index];
        let mut sin: Vec<u8> = match call.sin {
            Some(b) => {
                let mut v = b.to_vec();
                patch(&mut v, map);
                v
            }
            None => Vec::new(),
        };
        // dxdirect-authored struct-in patches (setup-time probes).
        for p in patches.iter().filter(|p| p.call == index) {
            if p.offset + p.data.len() <= sin.len() {
                sin[p.offset..p.offset + p.data.len()].copy_from_slice(&p.data);
                if self.trace {
                    eprintln!(
                        "native: setup patch call #{index} +{:#x} <= {} bytes",
                        p.offset,
                        p.data.len()
                    );
                }
            }
        }
        let scalars = call.scalars;
        if call.sout_sz as usize > SOUT_MAX {
            return Err(NativeError::OutTooBig(call.sout_sz as usize));
        }
        let mut sout = [0u8; SOUT_MAX];
        let mut sout_sz: usize = call.sout_sz as usize;
        // Mirror the C replay exactly: every captured call uses
        // scalar_out_cnt=0, so scalars-out must be NULL — passing a
        // scalar-out buffer for a handler that declares none fails with
        // 0xe00002c2 (verified empirically).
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

        // Record the live rid of every creation call (binding-domain
        // identity; see NativeSession::live_rids).
        if call.selector == 0x09 && sout_sz >= 8 {
            let rid =
                (u64::from_le_bytes(sout[0..8].try_into().unwrap()) & 0xFFFF_FFFF) as u32;
            if index < self.live_rids.len() {
                self.live_rids[index] = rid;
            }
        }

        // Learn VA maps from the OUTs, exactly like the C replay.
        if call.selector == 0x09 && sout_sz >= 0x30 && call.cap8 != 0 {
            let live8 = u64::from_le_bytes(sout[8..16].try_into().unwrap());
            let live16 = u64::from_le_bytes(sout[16..24].try_into().unwrap());
            map.add_range(call.cap8, live8, call.cap0x28);
            map.add(call.cap16, live16);
            // The region creation's OUT range field reflects the ACTUAL
            // allocation — a setup patch that enlarges the desc's size
            // field shows up here.
            if call.cap8 == REGION_CAPTURED_ADDRESS && sout_sz >= 0x30 {
                let live_size = u64::from_le_bytes(sout[0x28..0x30].try_into().unwrap());
                if live_size >= 0x20000 && live_size <= 1 << 30 {
                    self.region_size = live_size as usize;
                }
            }
            // The second region's rid (binding-domain identity).
            if call.cap8 == REGION20_CAPTURED_ADDRESS && sout_sz >= 8 {
                let rid =
                    (u64::from_le_bytes(sout[0..8].try_into().unwrap()) & 0xFFFF_FFFF) as u32;
                if rid != 0 {
                    self.region20_rid = rid;
                }
            }
        } else if call.selector == 0x0e && sout_sz >= 8 && call.cap0 != 0 {
            let live0 = u64::from_le_bytes(sout[0..8].try_into().unwrap());
            map.add_range(call.cap0, live0, call.capsz as u64);
        } else if call.selector == 0x10 && sout_sz >= 8 && call.cap0 != 0 {
            // The notification queue's OUT+0 is another captured buffer VA
            // that resource contents key off; the Python replay learns it
            // with a hardcoded 0x4000 range — without this the shmem content
            // restore writes to the stale captured address and SIGBUSes.
            let live0 = u64::from_le_bytes(sout[0..8].try_into().unwrap());
            map.add_range(call.cap0, live0, 0x4000);
            // The notification data queue: OUT+0 = IODataQueueMemory*,
            // OUT+8 = queue id (the C bring-up registers our own port
            // against this id after CREATE_NOTIFICATION_QUEUE).
            self.notif_live = live0;
            if sout_sz >= 12 {
                self.notif_id =
                    u32::from_le_bytes(sout[8..12].try_into().unwrap());
            }
        } else if call.selector == 0x07 && sout_sz >= 8 {
            self.queue_id = u64::from_le_bytes(sout[0..8].try_into().unwrap());
        }
        Ok(())
    }

    fn replay_mem(&mut self, mem: &crate::native_ops::NativeMem, map: &VaMap) -> Result<()> {
        let mut data = mem.data.to_vec();
        patch(&mut data, map);
        let target = map.remap(mem.address);
        if self.trace {
            eprintln!(
                "native: mem kind={} {:#x} -> target {:#x} size={}",
                mem.kind,
                mem.address,
                target,
                data.len()
            );
        }
        if mem.kind == 1 {
            // Record live addresses + baselines of the load-bearing
            // resources before writing.
            if mem.address == REGION_CAPTURED_ADDRESS {
                self.region_live = target;
                self.region_size = self.region_size.max(data.len());
                self.region_base = data.clone();
            } else if mem.address == REGION20_CAPTURED_ADDRESS {
                self.region20_live = target;
                self.region20_size = data.len();
            } else if mem.address == SHADER_CAPTURED_ADDRESS {
                self.shader_live = target;
                self.shader_base = data.clone();
            } else if is_cdm_record(&data) {
                self.cdm_live = target;
                self.cdm_base = data.clone();
            } else if let Some(sig_off) = find_bind_signature(&data) {
                self.bind_live = target + sig_off as u64;
                self.table_live = target;
                self.table_len = data.len();
                self.bind_sig_off = sig_off;
                self.bind_base = (0..BIND_ENTRIES)
                    .filter_map(|k| {
                        let off = sig_off + k * 8;
                        data.get(off..off + 8)
                            .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
                    })
                    .collect();
            }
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

    /// The region's binding rid base: a region byte offset `off` is
    /// bindable as rid REGION_RID + off (PROVEN on GPU: slot 1 redirected
    /// to 0x31000 made the kernel read region+0x1000).
    pub const REGION_RID: u32 = 0x30000;

    /// The live CPU address of the 128 KiB region resource (staging area).
    pub fn region_live(&self) -> u64 {
        self.region_live
    }

    /// The region's actual size (grows when a setup patch enlarges the
    /// creation desc's size field and the kext honors it).
    pub fn region_size(&self) -> usize {
        self.region_size.max(self.region_base.len())
    }

    /// The creations inserted mid-replay (see [`InsertRegion`]).
    pub fn inserted_regions(&self) -> &[InsertedRegion] {
        &self.inserted
    }

    /// Install an AUTHORED binding table inside an inserted region: copy
    /// the table's full image into it and relink the six content references
    /// (five u64 binding handles `{0x100<<32 | table_rid+off}` in shmem#2,
    /// plus the raw u32 entry pointer in stream#23's packed command
    /// structure — UNALIGNED at +0x2) from the table's captured rid to the
    /// inserted region's rid. From then on the kext resolves the table —
    /// and every dispatch's bind_slots — through the authored copy
    /// (examples/native_table_path + native_insert_unlock prove the
    /// mechanism; native_insert_persist proves it survives repeated
    /// dispatches).
    ///
    /// The relink is SURGICAL, not a range scan: the shader library
    /// contains code bytes that fall in the rid range (15 false positives)
    /// and shmem#1 has an unaligned straddle hit. Only the two known
    /// reference forms are patched.
    ///
    /// Requires a session set up with an insertion at step 32 (before the
    /// table-creation call [33]) so the inserted region lands in the
    /// first-29-slot registration window; the displaced table's own rid
    /// (0x108000-class) is then unresolvable, which is harmless — no
    /// reference reaches it.
    pub fn install_authored_table(&mut self, ins: &InsertedRegion) -> Result<()> {
        if self.bind_live == 0 || self.table_live == 0 {
            return Err(NativeError::NoResource("authored table"));
        }
        let table_cap_rid = (NATIVE_CALLS[33].cap0 & 0xFFFF_FFFF) as u32;
        // 1. Copy the table image into the inserted region.
        let len = self.table_len.min(ins.size);
        if len < self.bind_sig_off + BIND_ENTRIES * 8 {
            return Err(NativeError::NoResource("authored table image"));
        }
        // SAFETY: table_live maps the restored table resource image;
        // ins.va maps the inserted region resource (len <= ins.size).
        unsafe {
            let mut image = vec![0u8; len];
            std::ptr::copy_nonoverlapping(
                self.table_live as *const u8,
                image.as_mut_ptr(),
                len,
            );
            std::ptr::copy_nonoverlapping(
                image.as_ptr(),
                ins.va as *mut u8,
                len,
            );
        }
        // 2. Relink the six references (surgical rules — see doc).
        let handle_hi: u64 = 0x100u64 << 32;
        let entry_ref = table_cap_rid.wrapping_add(self.bind_sig_off as u32);
        let mut hits = 0usize;
        for &(_cap, live, mlen) in &self.mem_targets {
            let mut off = 0;
            while off + 8 <= mlen {
                // SAFETY: live mapping, off+8 <= mlen.
                let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u64) };
                if v & 0xFFFF_FFFF_0000_0000 == handle_hi {
                    let rid = (v & 0xFFFF_FFFF) as u32;
                    if rid.wrapping_sub(table_cap_rid) < 0xc000 {
                        let newv =
                            handle_hi | u64::from(ins.rid.wrapping_add(rid - table_cap_rid));
                        // SAFETY: same mapping.
                        unsafe {
                            std::ptr::write_unaligned((live + off as u64) as *mut u64, newv);
                        }
                        hits += 1;
                    }
                }
                off += 1;
            }
            let mut off = 0;
            while off + 4 <= mlen {
                // SAFETY: same mapping; off+4 <= mlen.
                let v = unsafe { std::ptr::read_unaligned((live + off as u64) as *const u32) };
                if v == entry_ref {
                    let newv = ins.rid.wrapping_add(self.bind_sig_off as u32);
                    // SAFETY: same mapping.
                    unsafe {
                        std::ptr::write_unaligned((live + off as u64) as *mut u32, newv);
                    }
                    hits += 1;
                }
                off += 1;
            }
        }
        if hits != 6 {
            return Err(NativeError::NoResource("authored table relink"));
        }
        // 3. Point dispatch's bind_slots at the authored entry array.
        self.bind_ref_live = ins.va + self.bind_sig_off as u64;
        Ok(())
    }

    /// The VA of the entry array the content references resolve to
    /// (non-zero only after [`install_authored_table`](Self::install_authored_table)).
    pub fn bind_ref_live(&self) -> u64 {
        self.bind_ref_live
    }

    /// The live rid of creation call `call_idx` (0 if not a creation).
    /// Captured counterpart: `NATIVE_CALLS[call_idx].cap0 & 0xFFFF_FFFF`.
    pub fn live_rid(&self, call_idx: usize) -> u32 {
        self.live_rids.get(call_idx).copied().unwrap_or(0)
    }

    /// Map a captured VA to its live address (identity when unmapped).
    pub fn live_va(&self, captured_va: u64) -> u64 {
        self.map.remap(captured_va)
    }

    /// Every restored kind-1 memory image: (captured VA, live VA, len).
    pub fn mem_targets(&self) -> &[(u64, u64, usize)] {
        &self.mem_targets
    }

    /// The live CPU address of the second captured region (creation #20).
    pub fn region20_live(&self) -> u64 {
        self.region20_live
    }

    /// The second region's binding rid (learned from the creation OUT;
    /// deterministic — equals [`REGION20_RID`]).
    pub fn region20_rid(&self) -> u32 {
        if self.region20_rid != 0 {
            self.region20_rid
        } else {
            REGION20_RID
        }
    }

    /// The second region's size in bytes.
    pub fn region20_size(&self) -> usize {
        self.region20_size
    }

    /// (live CPU mapping, size) of region20 — a stable snapshot for
    /// off-thread readers (the mapping lives as long as the session;
    /// v5.2's mover thread reads through it without touching the
    /// session lock).
    pub fn region20_snapshot(&self) -> (u64, usize) {
        (self.region20_live, self.region20_size)
    }

    /// Read `len` bytes from the second region at offset `off`.
    /// Read region #20 into a caller buffer (single-pass — the
    /// pipelined copy path reads its dst directly into the output
    /// slice, no intermediate Vec).
    pub fn region20_read_into(&self, off: usize, dst: &mut [u8]) -> Result<()> {
        if self.region20_live == 0 || off + dst.len() > self.region20_size {
            return Err(NativeError::NoResource("region20 read_into"));
        }
        // SAFETY: region20_live maps region20_size bytes; off+len <= size.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (self.region20_live + off as u64) as *const u8,
                dst.as_mut_ptr(),
                dst.len(),
            );
        }
        Ok(())
    }

    pub fn region20_read(&self, off: usize, len: usize) -> Result<Vec<u8>> {
        if self.region20_live == 0 || off + len > self.region20_size {
            return Err(NativeError::NoResource("region20 read"));
        }
        let mut out = vec![0u8; len];
        // SAFETY: region20_live is the kext mapping of the restored
        // region #20 resource (region20_size bytes).
        unsafe {
            std::ptr::copy_nonoverlapping(
                (self.region20_live + off as u64) as *const u8,
                out.as_mut_ptr(),
                len,
            );
        }
        Ok(out)
    }

    /// Write bytes into the second region at offset `off`.
    pub fn region20_write(&self, off: usize, data: &[u8]) -> Result<()> {
        if self.region20_live == 0 || off + data.len() > self.region20_size {
            return Err(NativeError::NoResource("region20 write"));
        }
        // SAFETY: region20_live is the kext mapping of the restored
        // region #20 resource (region20_size bytes).
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                (self.region20_live + off as u64) as *mut u8,
                data.len(),
            );
        }
        Ok(())
    }

    /// Re-issue the captured queue activation (selector 0x1c, scalars
    /// [1, 1] — queue id 1, per the capture). Probes whether activation
    /// re-snapshots the kext's binding domain: if so, resources created
    /// AFTER the first activation (the "late" family) might become
    /// bindable. Returns the kern_return as Ok(()) on success.
    pub fn reactivate(&self) -> Result<()> {
        let scalars = [1u64, 1];
        let kr = unsafe {
            crate::ffi::IOConnectCallMethod(
                self.conn,
                0x1c,
                scalars.as_ptr(),
                2,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if kr != 0 {
            return Err(NativeError::Iokit("reactivate (0x1c)", kr));
        }
        Ok(())
    }

    /// Read `len` bytes from inserted region `i` at offset `off`.
    pub fn inserted_read(&self, i: usize, off: usize, len: usize) -> Result<Vec<u8>> {
        let ir = self
            .inserted
            .get(i)
            .ok_or(NativeError::NoResource("inserted region"))?;
        if off + len > ir.size {
            return Err(NativeError::NoResource("inserted region read"));
        }
        let mut out = vec![0u8; len];
        // SAFETY: ir.va is the kext-provided mapping of the inserted
        // resource (size >= off + len).
        unsafe {
            std::ptr::copy_nonoverlapping((ir.va + off as u64) as *const u8, out.as_mut_ptr(), len);
        }
        Ok(out)
    }

    /// Write bytes into inserted region `i` at offset `off`.
    pub fn inserted_write(&self, i: usize, off: usize, data: &[u8]) -> Result<()> {
        let ir = self
            .inserted
            .get(i)
            .ok_or(NativeError::NoResource("inserted region"))?;
        if off + data.len() > ir.size {
            return Err(NativeError::NoResource("inserted region write"));
        }
        // SAFETY: ir.va is the kext-provided mapping of the inserted
        // resource (size >= off + data.len()).
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), (ir.va + off as u64) as *mut u8, data.len());
        }
        Ok(())
    }

    /// Read `len` bytes from the region at byte offset `off`.
    pub fn region_read(&self, off: usize, len: usize) -> Result<Vec<u8>> {
        if off + len > self.region_size.max(self.region_base.len()) {
            return Err(NativeError::NoResource("region read"));
        }
        let mut out = vec![0u8; len];
        // SAFETY: the region mapping covers region_base.len() bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (self.region_live + off as u64) as *const u8,
                out.as_mut_ptr(),
                len,
            );
        }
        Ok(out)
    }

    /// Write raw bytes into the region at byte offset `off` (outside a
    /// dispatch — e.g. staging a copy source before submitting).
    pub fn region_write(&self, off: usize, data: &[u8]) -> Result<()> {
        if off + data.len() > self.region_size.max(self.region_base.len()) {
            return Err(NativeError::NoResource("region write"));
        }
        // SAFETY: the region mapping covers region_base.len() bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                (self.region_live + off as u64) as *mut u8,
                data.len(),
            );
        }
        Ok(())
    }

    /// Dequeue any pending completion entries from the notification data
    /// queue. The kext posts one per job; an undrained ring (and the
    /// absence of a notification port) stalls the job pipeline after ~24
    /// completions. Returns the number of entries drained.
    /// Peek: does this connection's notification ring hold at least one
    /// record? A pure shared-memory check (no dequeue) — the cheap side
    /// of a completion wait.
    pub fn notifications_pending(&self) -> bool {
        if self.notif_live == 0 {
            return false;
        }
        // SAFETY: notif_live is the kext-shared IODataQueueMemory mapping.
        unsafe { crate::ffi::IODataQueueDataAvailable(self.notif_live as *const c_void) != 0 }
    }

    /// Total notifications drained on this connection since setup (the
    /// per-job completion accounting: one record per finished dispatch,
    /// if the kext's semantics hold — see examples/native_notify_probe).
    pub fn notifications_drained(&self) -> u64 {
        self.notif_drained.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn drain_notifications(&self) -> usize {
        if self.notif_live == 0 {
            return 0;
        }
        let mut drained = 0usize;
        // SAFETY: notif_live is the kext-shared IODataQueueMemory mapping
        // created by the 0x10 call on this connection; the entry buffer is
        // 256 bytes (the C bring-up's dequeue size).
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
        self.notif_drained
            .fetch_add(drained as u64, std::sync::atomic::Ordering::Relaxed);
        drained
    }

    /// Like [`drain_notifications`](Self::drain_notifications), but returns
    /// each entry's (start_ns, end_ns, status) — the kext's per-job
    /// completion record (entry+0x08/+0x10/+0x18, matching the C
    /// bring-up). A non-zero status is the job's error code: the direct
    /// signal for why a dispatch produced no GPU output.
    pub fn drain_notifications_verbose(&self) -> Vec<(u64, u64, u64)> {
        let mut out = Vec::new();
        if self.notif_live == 0 {
            return out;
        }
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
                let start_ns =
                    u64::from_le_bytes(entry[0x08..0x10].try_into().unwrap());
                let end_ns = u64::from_le_bytes(entry[0x10..0x18].try_into().unwrap());
                let status = u64::from_le_bytes(entry[0x18..0x20].try_into().unwrap());
                out.push((start_ns, end_ns, status));
                if out.len() > 4096 {
                    break; // runaway guard
                }
            }
        }
        self.notif_drained
            .fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
        out
    }

    /// Reset the load-bearing resources to their baselines, apply the
    /// dispatch overrides and submit via trap0. Returns after the kext
    /// accepted the submit; use [`poll_output`](Self::poll_output) for the
    /// GPU result.
    pub fn dispatch(&mut self, options: &DispatchOptions) -> Result<()> {
        let t_drain = std::time::Instant::now();
        // 0. Drain pending completions so the notification ring never
        // fills (the stall's root cause).
        self.drain_notifications();
        self.disp_ns_drain
            .fetch_add(t_drain.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        let t_apply = std::time::Instant::now();
        // 1. Reset to baselines (skippable — see DispatchOptions::skip_restore).
        if self.region_live == 0 {
            return Err(NativeError::NoResource("region"));
        }
        if !options.skip_restore {
            // SAFETY: the live mappings are at least as large as the
            // baselines captured from this connection's own resources.
            unsafe {
                if !self.shader_base.is_empty() && self.shader_live != 0 {
                    std::ptr::copy_nonoverlapping(
                        self.shader_base.as_ptr(),
                        self.shader_live as *mut u8,
                        self.shader_base.len(),
                    );
                }
                if !self.cdm_base.is_empty() && self.cdm_live != 0 {
                    std::ptr::copy_nonoverlapping(
                        self.cdm_base.as_ptr(),
                        self.cdm_live as *mut u8,
                        self.cdm_base.len(),
                    );
                }
                for (k, &entry) in self.bind_base.iter().enumerate() {
                    let at = self.bind_live + (k * 8) as u64;
                    std::ptr::write_unaligned(at as *mut u64, entry);
                }
                std::ptr::copy_nonoverlapping(
                    self.region_base.as_ptr(),
                    self.region_live as *mut u8,
                    self.region_base.len(),
                );
                // Zero the grown tail (beyond the captured 128 KiB image)
                // so stale data never masquerades as a fresh GPU result.
                let tail = self.region_size.saturating_sub(self.region_base.len());
                if tail > 0 {
                    std::ptr::write_bytes(
                        (self.region_live + self.region_base.len() as u64) as *mut u8,
                        0,
                        tail,
                    );
                }
            }
        }

        // 2. Apply dxdirect overrides.
        if let Some(vals) = options.own_a {
            self.write_region_floats(0, &vals)?;
            if self.trace {
                eprintln!("native: dispatch own a {vals:?}");
            }
        }
        if let Some(vals) = options.region_b {
            self.write_region_floats(0x100, &vals)?;
            if self.trace {
                eprintln!("native: dispatch own b {vals:?}");
            }
        }
        for &(off, vals) in &options.region_writes {
            self.write_region_floats(off, &vals)?;
            if self.trace {
                eprintln!("native: dispatch region write {vals:?} -> +{off:#x}");
            }
        }
        for (off, data) in &options.region_raw_writes {
            if off + data.len() > self.region_size.max(self.region_base.len()) {
                return Err(NativeError::NoResource("region raw write"));
            }
            // SAFETY: the region mapping covers region_base.len() bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    (self.region_live + *off as u64) as *mut u8,
                    data.len(),
                );
            }
            if self.trace {
                eprintln!("native: dispatch region raw write {} bytes -> +{off:#x}", data.len());
            }
        }
        for &(slot, rid) in &options.bind_slots {
            // Authored-table sessions redirect through the entry array the
            // CONTENT REFERENCES resolve to (bind_ref_live); plain sessions
            // use bind_live. Both hold >= BIND_ENTRIES entries.
            let table_at = if self.bind_ref_live != 0 {
                self.bind_ref_live
            } else {
                self.bind_live
            };
            let at = table_at + u64::from(slot) * 8;
            // SAFETY: table_at points at >= BIND_ENTRIES entries.
            unsafe {
                let cur = std::ptr::read_unaligned(at as *const u64);
                let next = (cur & 0xFFFF_FFFF_0000_0000) | u64::from(rid);
                std::ptr::write_unaligned(at as *mut u64, next);
            }
            if self.trace {
                eprintln!("native: dispatch bind slot {slot} -> rid {rid:#x}");
            }
        }
        for &(off, val) in &options.cdm_patches {
            let o = usize::try_from(off).map_err(|_| NativeError::NoResource("cdm"))?;
            if self.cdm_live != 0 && o + 4 <= self.cdm_base.len() {
                // SAFETY: cdm_live maps >= the captured CDM resource.
                unsafe {
                    std::ptr::write_unaligned((self.cdm_live + o as u64) as *mut u32, val);
                }
                if self.trace {
                    eprintln!("native: dispatch CDM patch +{off:#x}={val:#x}");
                }
            }
        }
        for &(off, byte) in &options.shader_patches {
            if self.shader_live != 0 && off < self.shader_base.len() {
                // SAFETY: shader_live maps >= the captured library.
                unsafe {
                    std::ptr::write_volatile(
                        (self.shader_live + off as u64) as *mut u8,
                        byte,
                    );
                }
                if self.trace {
                    eprintln!("native: dispatch shader patch +{off:#x}={byte:#x}");
                }
            }
        }

        // 3. Submit: snap {record_type, submit_flags, reserved=0, cb0, cb1}
        // + 40B zero; descriptors zeroed (proven decorative); p4 = snap +
        // p4_offset. The snap buffer is 16-byte aligned (the kext's fast
        // path requires it); descriptor blocks live inside it past p4.
        self.disp_ns_apply
            .fetch_add(t_apply.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        let t_submit = std::time::Instant::now();
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: raw is a fresh out-param; 16 <= align, size sane.
        let prc = unsafe { sys::posix_memalign(&mut raw, 16, 0x140) };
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
            sys::IOConnectTrap4(
                self.conn,
                0,
                self.queue_id as usize,
                NATIVE_TRAP.0 as usize,
                base,
                base + NATIVE_TRAP.1 as usize,
            )
        };
        // SAFETY: raw came from posix_memalign; the kext consumed the snap
        // synchronously (trap0 returned).
        unsafe { sys::free(raw) };
        self.disp_ns_submit
            .fetch_add(t_submit.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        self.disp_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if kr != 0 {
            return Err(NativeError::Iokit("trap0", kr));
        }
        if self.trace {
            eprintln!("native: dispatch submitted (queue={})", self.queue_id);
        }
        Ok(())
    }

    /// dispatch() phase timing: (drain_ns, apply_ns, submit_ns,
    /// dispatches) — divide by `dispatches` for per-dispatch averages.
    pub fn dispatch_timing(&self) -> (u64, u64, u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.disp_ns_drain.load(Relaxed),
            self.disp_ns_apply.load(Relaxed),
            self.disp_ns_submit.load(Relaxed),
            self.disp_count.load(Relaxed),
        )
    }

    /// Stage raw bytes DIRECTLY into the region's CPU mapping — the
    /// zero-copy alternative to `DispatchOptions::region_raw_writes`
    /// (the write lands NOW instead of inside dispatch(); safe because
    /// nothing between this call and the dispatch touches region #2 when
    /// `skip_restore` is set and no other region writes are given).
    pub fn stage_region_raw(&mut self, off: usize, data: &[u8]) -> Result<()> {
        if self.region_live == 0 {
            return Err(NativeError::NoResource("region"));
        }
        if off + data.len() > self.region_size.max(self.region_base.len()) {
            return Err(NativeError::NoResource("region raw stage"));
        }
        // SAFETY: the region mapping covers region_base.len() bytes;
        // the bounds check above used the same effective size.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                (self.region_live + off as u64) as *mut u8,
                data.len(),
            );
        }
        Ok(())
    }

    fn write_region_floats(&self, off: usize, vals: &[f32; 4]) -> Result<()> {
        if off + 16 > self.region_size.max(self.region_base.len()) {
            return Err(NativeError::NoResource("region offset"));
        }
        let bytes: Vec<u8> = vals.iter().flat_map(|f| f.to_le_bytes()).collect();
        // SAFETY: the region mapping covers region_base.len() bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (self.region_live + off as u64) as *mut u8,
                bytes.len(),
            );
        }
        Ok(())
    }

    /// Read `len` bytes from the live output resource.
    pub fn read_output(&self, len: usize) -> Result<Vec<u8>> {
        if self.expected_target == 0 {
            return Err(NativeError::NoExpectedTarget);
        }
        let mut out = vec![0u8; len];
        // SAFETY: expected_target is a live CPU mapping of the output
        // resource registered on this connection.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.expected_target as *const u8,
                out.as_mut_ptr(),
                len,
            );
        }
        Ok(out)
    }

    /// Poll the output until it equals `expected` or `timeout` elapses.
    /// Returns true on match.
    pub fn poll_output(&self, expected: &[u8], timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let actual = self.read_output(expected.len())?;
            if actual == expected {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Setup statistics (calls replayed, resources restored).
    pub fn setup_stats(&self) -> (usize, usize) {
        (self.setup_calls, self.setup_mem_writes)
    }
}

impl Drop for NativeSession {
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

/// Find the binding table's slot-0 entry signature in a resource image.
fn find_bind_signature(data: &[u8]) -> Option<usize> {
    let mut off = 0;
    while off + 8 <= data.len() {
        let v = u64::from_le_bytes(data[off..off + 8].try_into().unwrap());
        if (v & 0xFFFF_FFFF) == BIND_SIG_LO && (v >> 32) == BIND_SIG_HI {
            return Some(off);
        }
        off += 4;
    }
    None
}

/// Replay the captured add-compute with default options.
pub fn replay_add(timeout: Duration) -> Result<ReplayReport> {
    replay_add_with(&ReplayOptions::default(), timeout)
}

/// One-shot wrapper: setup a session, apply `options` as a single dispatch,
/// poll the output. See [`NativeSession`] for the persistent form.
pub fn replay_add_with(options: &ReplayOptions, timeout: Duration) -> Result<ReplayReport> {
    let trace = std::env::var_os("DXD_AGX_NATIVE_TRACE").is_some();
    let mut session = NativeSession::setup(trace)?;
    let (calls, mem_writes) = session.setup_stats();
    let queue_id = session.queue_id();

    let dispatch = DispatchOptions {
        own_a: options.own_a,
        region_b: options.region_b,
        region_writes: options.region_writes.clone(),
        region_raw_writes: Vec::new(),
        bind_slots: options.bind_slots.clone(),
        cdm_patches: options.cdm_patches.clone(),
        shader_patches: options.shader_patches.clone(),
        skip_restore: false,
    };
    session.dispatch(&dispatch)?;

    // Expected-output resolution: explicit override wins; otherwise an
    // own-data run expects a[i] + b[i] with a = own_a (or the captured
    // {1,2,3,4}) and b = region_b override (or the captured {10,20,30,40}).
    let expected = if let Some(override_bytes) = &options.expected_override {
        override_bytes.clone()
    } else if options.own_a.is_some() || options.region_b.is_some() {
        let a = options.own_a.unwrap_or(CAPTURED_A);
        let b = options.region_b.unwrap_or(CAPTURED_B);
        a.iter().zip(b).flat_map(|(x, y)| (x + y).to_le_bytes()).collect()
    } else {
        // The captured expected image (kind-3 memory op): read it back from
        // the table via the session's knowledge — simplest is to reuse the
        // captured blob; its size matches the output.
        NATIVE_MEMS
            .iter()
            .find(|m| m.kind == 3)
            .map(|m| m.data.to_vec())
            .unwrap_or_default()
    };

    let passed = session.poll_output(&expected, timeout)?;
    let actual = session.read_output(expected.len()).unwrap_or_default();

    Ok(ReplayReport {
        calls,
        mem_writes,
        queue_id,
        expected,
        actual,
        passed,
    })
}