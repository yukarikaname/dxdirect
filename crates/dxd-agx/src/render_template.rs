//! G18G render template extraction — the M2 "method 1: template rewrite" model.
//!
//! Offline RE of the G18G triangle capture (`refs/tri_m6.cap`) established
//! (NOTES-macos27-G18.md, "M2 template rewrite"):
//!
//!   * the capture is a setup SEQUENCE: 39 `NEW_RESOURCE` calls + queue
//!     create / notification queue / queue finalize / 2 shared-memory
//!     allocations, 26 resource memory regions, 2 trap-aux descriptors,
//!     1 TRAP0 submit and 1 expected-output word;
//!   * no captured region holds a 64-bit GPU-VA reference to another
//!     region: resource bindings and VAs live entirely in kext-internal
//!     tables built from the setup calls — the setup sequence IS the
//!     binding carrier;
//!   * each `NEW_RESOURCE` request is a fixed 0x68-byte struct whose
//!     fields decode cleanly (child flag, type code, size, parent VA/id,
//!     config) and whose reply (0x58 bytes) carries the GPU VA, CPU map,
//!     creation id and size.
//!
//! Method 1 (template rewrite, chosen for the M2 render path): catch the
//! capture as a template, substitute only semantically-known payload
//! regions (render streams, vertex data, uniforms, program blobs) and
//! keep the setup sequence + every unknown state byte verbatim. This
//! module is the offline half of that plan: it extracts the setup map
//! and payload regions from a capture, pins the template's invariants,
//! and lets a caller rewrite a payload region and emit the patched event
//! list again (`RenderTemplate::to_events`). It never touches the GPU.

use crate::cap::{
    self, CAP_MEMORY_EXPECTED, CAP_MEMORY_RESOURCE, CAP_MEMORY_TRAP_AUX, CapCall, CapEvent,
    CapMemory, CapTrap, SEL_NEW_RESOURCE, SEL_NOTIF_QUEUE, SEL_SHMEM,
};

/// Size of the `NEW_RESOURCE` request struct (`struct_in`).
pub const NEW_RESOURCE_IN_LEN: usize = 0x68;
/// Size of the `NEW_RESOURCE` reply struct (`cap_struct`).
pub const NEW_RESOURCE_OUT_LEN: usize = 0x58;

/// Request `w0` flag marking a CHILD VIEW into a parent heap. Child views
/// have no separate allocation: the reply's `gpu_va` is zero and the
/// child's address is `parent_va + offset`, carried in the request.
pub const NR_FLAG_CHILD: u32 = 0x80;

/// Resource type codes observed in the G18G triangle capture.
/// 0x0430 = program blobs + record tables, 0x0470 = parent heap,
/// 0x0c30 = child view of a heap, 0x8430 = record table (second kind),
/// 0x4430 = buffer-backed resources (streams, vertex data, state, pools),
/// 0xc430 = scratch pools.
pub const TYPE_PROGRAM: u32 = 0x0430;
pub const TYPE_HEAP: u32 = 0x0470;
pub const TYPE_HEAP_VIEW: u32 = 0x0c30;
pub const TYPE_TABLE: u32 = 0x8430;
pub const TYPE_BUFFER: u32 = 0x4430;
pub const TYPE_SCRATCH: u32 = 0xc430;

/// Request `@0x30` marker set on the two heaps that own child views.
pub const NR_MARK_OWNER: u64 = 1;
/// Request `@0x0c` constant on all 39 requests.
pub const NR_ONE_0C: u32 = 1;
/// Request `@0x10` constant on all 39 requests.
pub const NR_FLAGS_10: u32 = 0x0100_0101;

/// A `NEW_RESOURCE` request, decoded from the 0x68-byte `struct_in`.
///
/// The remaining bytes not represented here are zero in every captured
/// request (`@0x04`, `@0x18..0x30`, `@0x4c`, and the high halves of all
/// u64 fields). [`Self::encode`] reproduces all 39 captured requests
/// byte-identically (enforced by a test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NewResourceRequest {
    /// `@0x00`: 0 for an allocation, [`NR_FLAG_CHILD`] for a heap view.
    pub w0: u32,
    /// `@0x08`: internal size class (0x10001 / 0x10000 / 0x18000 / 0x1ab40).
    pub internal_size: u32,
    /// `@0x0c`: constant 1.
    pub one_0c: u32,
    /// `@0x10`: constant 0x01000101.
    pub flags_10: u32,
    /// `@0x14`: resource type code (see `TYPE_*`).
    pub type_code: u32,
    /// `@0x30`: 1 on the two heaps that own child views, else 0.
    pub mark_30: u64,
    /// `@0x38`: child view address (`parent_va + offset`), else 0.
    pub child_va: u64,
    /// `@0x40`: parent heap base VA for child views, else 0.
    pub parent_va: u64,
    /// `@0x48`: region size in bytes.
    pub size: u64,
    /// `@0x50`: parent creation id for child views (`reply.id` of the
    /// parent), else 0.
    pub parent_id: u64,
    /// `@0x58`: per-resource config word.
    pub config: u64,
    /// `@0x60`: opaque CPU-side auxiliary value (process pointer-ish).
    pub aux: u64,
}

impl NewResourceRequest {
    /// Decode a request from `struct_in`.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < NEW_RESOURCE_IN_LEN {
            return None;
        }
        let g32 = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let g64 = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
        Some(Self {
            w0: g32(0x00),
            internal_size: g32(0x08),
            one_0c: g32(0x0c),
            flags_10: g32(0x10),
            type_code: g32(0x14),
            mark_30: g64(0x30),
            child_va: g64(0x38),
            parent_va: g64(0x40),
            size: g64(0x48),
            parent_id: g64(0x50),
            config: g64(0x58),
            aux: g64(0x60),
        })
    }

    /// Encode into the 0x68-byte request struct.
    pub fn encode(&self) -> [u8; NEW_RESOURCE_IN_LEN] {
        let mut out = [0u8; NEW_RESOURCE_IN_LEN];
        let p32 = |out: &mut [u8; NEW_RESOURCE_IN_LEN], o: usize, v: u32| {
            out[o..o + 4].copy_from_slice(&v.to_le_bytes());
        };
        let p64 = |out: &mut [u8; NEW_RESOURCE_IN_LEN], o: usize, v: u64| {
            out[o..o + 8].copy_from_slice(&v.to_le_bytes());
        };
        p32(&mut out, 0x00, self.w0);
        p32(&mut out, 0x08, self.internal_size);
        p32(&mut out, 0x0c, self.one_0c);
        p32(&mut out, 0x10, self.flags_10);
        p32(&mut out, 0x14, self.type_code);
        p64(&mut out, 0x30, self.mark_30);
        p64(&mut out, 0x38, self.child_va);
        p64(&mut out, 0x40, self.parent_va);
        p64(&mut out, 0x48, self.size);
        p64(&mut out, 0x50, self.parent_id);
        p64(&mut out, 0x58, self.config);
        p64(&mut out, 0x60, self.aux);
        out
    }

    /// True when this request creates a child view into a parent heap.
    pub fn is_child(&self) -> bool {
        self.w0 == NR_FLAG_CHILD
    }

    /// Byte offset of a child view inside its parent heap; 0 for roots.
    pub fn child_offset(&self) -> u64 {
        if self.is_child() {
            self.child_va.wrapping_sub(self.parent_va)
        } else {
            0
        }
    }
}

/// A `NEW_RESOURCE` reply, decoded from the 0x58-byte `cap_struct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NewResourceReply {
    /// `@0x00`: allocator handle `(tag << 32) | offset` (tag 0x100 for
    /// heap-backed tagged allocations, 0 for scratch-pool offsets).
    pub handle: u64,
    /// `@0x08`: GPU VA (zero for child views — they live inside the
    /// parent heap at `request.child_va`).
    pub gpu_va: u64,
    /// `@0x10`: CPU mapping of the allocation (kext-internal view).
    pub cpu_map: u64,
    /// `@0x24`: creation-order id (1-based; the high word of the u64 at
    /// `@0x20`).
    pub id: u32,
    /// `@0x28`: allocation size in bytes.
    pub size: u64,
    /// `@0x30`: submission sequence-ish counter (opaque).
    pub seq: u64,
    /// `@0x38`: per-destroy counter (opaque).
    pub counter: u64,
    /// `@0x50`: bytes from this view to the end of its parent
    /// (`parent size - offset`; equals `size` for roots).
    pub tail: u64,
}

impl NewResourceReply {
    /// Decode a reply from `cap_struct`.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < NEW_RESOURCE_OUT_LEN {
            return None;
        }
        let g32 = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let g64 = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
        Some(Self {
            handle: g64(0x00),
            gpu_va: g64(0x08),
            cpu_map: g64(0x10),
            id: g32(0x24),
            size: g64(0x28),
            seq: g64(0x30),
            counter: g64(0x38),
            tail: g64(0x50),
        })
    }
}

/// Role of a captured memory region in the triangle template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionRole {
    /// High-entropy program blob (type 0x430, non-record layout).
    ProgramBlob,
    /// Size-prefixed record table (type 0x430 / 0x8430; record header
    /// `0x40` / `0x80` / `0x100` repeats as the next record's length).
    MetadataTable,
    /// Parent heap that receives the rendered pixel ([`OUTPUT_OFFSET_IN_HEAP`]).
    OutputHeap,
    /// Parent heap with a child view but no visible content.
    EmptyHeap,
    /// Vertex/pipeline data buffer holding the 0.5/0.5 f32 pair at +0x40.
    VertexData,
    /// Fixed state/pipeline buffer (`0x100020`, `0x100`, `0x100120`, `0x100`).
    PipelineState,
    /// Short render draw stream (`11 05` header, 138 effective bytes).
    StreamShort,
    /// Long render draw stream (`11 05` header, 1998 effective bytes).
    StreamLong,
    /// Constant buffer `{8, 8, 0, 1.0f}` (16 bytes).
    UniformBlock,
    /// Scratch pool (type 0xc430).
    ScratchPool,
    /// Remaining buffer-backed pool (type 0x4430, no other signature).
    PoolBuffer,
    /// Notification-queue allocation (reply of `SEL_NOTIF_QUEUE`).
    NotifQueue,
    /// Shared-memory allocation (reply of `SEL_SHMEM`).
    Shmem,
    /// No signature matched.
    Unknown,
}

impl RegionRole {
    /// True for regions that carry replaceable payload content.
    pub fn is_payload(self) -> bool {
        matches!(
            self,
            Self::ProgramBlob
                | Self::MetadataTable
                | Self::VertexData
                | Self::PipelineState
                | Self::StreamShort
                | Self::StreamLong
                | Self::UniformBlock
        )
    }
}

/// Captured draw-stream signatures.
pub const STREAM_HEAD: [u8; 2] = [0x11, 0x05];
pub const STREAM_SHORT_EFFECTIVE_LEN: usize = 138;
pub const STREAM_LONG_EFFECTIVE_LEN: usize = 1998;

/// The rendered pixel sits at this offset inside the output heap
/// (`0x104d30000 + 0x290 = 0x104d30290`).
pub const OUTPUT_OFFSET_IN_HEAP: usize = 0x290;
/// Expected output word (BGRA red): `00 00 ff ff`.
pub const EXPECTED_PIXEL: [u8; 4] = [0x00, 0x00, 0xff, 0xff];

/// Vertex position bytes of the fullscreen triangle in heap child #09
/// (offset 0x800): `(-1,-1), (3,-1), (-1,3)` as six little-endian f32.
pub const HEAP_VERTEX_POSITIONS: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
/// Byte offset of the vertex positions inside the output heap.
pub const HEAP_VERTEX_OFFSET: usize = 0x800;

/// Tag of the live render-target surface record in the SECOND shmem
/// (surface directory): u32 LE `01 c0 30 00` at +0x604, then u32 0, W at
/// +0x60c, H at +0x610, the 1MB allocation size at +0x614. GPU-proven
/// (NOTES 2026-12-30 "RENDER-TARGET DIMENSIONS ARE AUTHORED"): patching
/// W/H re-renders the pass at the authored extent; the 1MB region's own
/// {W,H,0,1.0f} header and the 0x9b4 mirror are inert copies at replay.
pub const SHMEM2_RT_RECORD_TAG_AT: usize = 0x604;
pub const SHMEM2_RT_RECORD_TAG: [u8; 4] = [0x01, 0xc0, 0x30, 0x00];
pub const SHMEM2_RT_DIMS_W: usize = 0x60c;
pub const SHMEM2_RT_DIMS_H: usize = 0x610;

/// Live clear-color float4 (R,G,B,A) offset inside the PipelineState
/// region. The +0x170 copy is a record mirror (inert at replay); +0x470
/// is GPU-proven live (NOTES "Clear color carrier GPU-proven").
pub const PIPELINE_CLEAR_COLOR: usize = 0x470;

/// Live pixel-format byte offset inside the PipelineState region (record
/// 3 surface descriptor @+0x620). GPU-proven: 0xc6 renders BGRA8Unorm,
/// 0xe4 renders RGBA8Unorm (red fragment swaps to blue). The +0x624 byte
/// is the resolve-layout field (also live: 0x80->0xe4 doubled the row
/// pitch). Records 1/2 format bytes (+0x22/+0x322) are inert for this pass.
pub const PIPELINE_PIXEL_FORMAT: usize = 0x622;
pub const PIXEL_FORMAT_BGRA8_UNORM: u8 = 0xc6;
pub const PIXEL_FORMAT_RGBA8_UNORM: u8 = 0xe4;

/// Pixel formats for the authored surface descriptor (GPU-verified byte values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8Unorm,
    Rgba8Unorm,
}

impl PixelFormat {
    /// The surface-descriptor byte for this format.
    pub fn byte(self) -> u8 {
        match self {
            Self::Bgra8Unorm => PIXEL_FORMAT_BGRA8_UNORM,
            Self::Rgba8Unorm => PIXEL_FORMAT_RGBA8_UNORM,
        }
    }
}

/// One captured resource memory region (kind 1).
#[derive(Debug, Clone)]
pub struct TemplateRegion {
    pub address: u64,
    /// Allocation size (the captured buffer's full length).
    pub size: usize,
    /// Effective length: last non-zero byte + 1 (regions are zero-padded
    /// to the full allocation size).
    pub effective_len: usize,
    pub role: RegionRole,
    /// Full region bytes (allocation-sized, zero-padded).
    pub data: Vec<u8>,
}

/// One decoded `NEW_RESOURCE` call: request + reply + call index.
#[derive(Debug, Clone)]
pub struct TemplateResource {
    pub call_index: usize,
    pub request: NewResourceRequest,
    pub reply: NewResourceReply,
}

/// Errors from template extraction.
#[derive(Debug)]
pub enum TemplateError {
    Cap(cap::CapError),
    /// A required capture element is missing.
    Missing(&'static str),
    /// A capture element has an unexpected shape.
    BadShape(&'static str),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cap(e) => write!(f, "capture: {e}"),
            Self::Missing(what) => write!(f, "template: missing {what}"),
            Self::BadShape(what) => write!(f, "template: unexpected shape: {what}"),
        }
    }
}

impl std::error::Error for TemplateError {}

/// Effective length of a captured region: last non-zero byte + 1.
pub fn effective_len(data: &[u8]) -> usize {
    data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    data.get(off..off + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn f32_at(data: &[u8], off: usize) -> Option<f32> {
    data.get(off..off + 4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
}

/// A size-prefixed record table: the first u32 is a small record length
/// (0x40/0x80/0x100) and the u32 at that offset is another record length.
fn is_record_table(data: &[u8]) -> bool {
    let len_ok = |v: Option<u32>| matches!(v, Some(0x40 | 0x80 | 0x100));
    let Some(head) = u32_at(data, 0) else {
        return false;
    };
    if !len_ok(Some(head)) {
        return false;
    }
    len_ok(u32_at(data, head as usize))
}

/// Classify a root resource region from its request + content signature.
/// `contains_expected` is true when the expected-output word lies inside
/// this region.
fn classify_root(req: &NewResourceRequest, data: &[u8], contains_expected: bool) -> RegionRole {
    match req.type_code {
        TYPE_HEAP if contains_expected => RegionRole::OutputHeap,
        TYPE_HEAP => RegionRole::EmptyHeap,
        TYPE_SCRATCH => RegionRole::ScratchPool,
        TYPE_PROGRAM | TYPE_TABLE if is_record_table(data) => RegionRole::MetadataTable,
        TYPE_PROGRAM | TYPE_TABLE => RegionRole::ProgramBlob,
        TYPE_BUFFER => {
            if data.starts_with(&STREAM_HEAD) {
                match effective_len(data) {
                    STREAM_SHORT_EFFECTIVE_LEN => RegionRole::StreamShort,
                    STREAM_LONG_EFFECTIVE_LEN => RegionRole::StreamLong,
                    _ => RegionRole::Unknown,
                }
            } else if f32_at(data, 0x40) == Some(0.5) && f32_at(data, 0x44) == Some(0.5) {
                RegionRole::VertexData
            } else if u32_at(data, 0) == Some(0x0010_0020) && u32_at(data, 8) == Some(0x0010_0120) {
                RegionRole::PipelineState
            } else if effective_len(data) == 16
                && u32_at(data, 0) == Some(8)
                && u32_at(data, 4) == Some(8)
                && u32_at(data, 8) == Some(0)
            {
                RegionRole::UniformBlock
            } else {
                RegionRole::PoolBuffer
            }
        }
        _ => RegionRole::Unknown,
    }
}

/// The extracted G18G render template: setup calls, resolved resources,
/// classified memory regions, trap and expected output.
#[derive(Debug, Clone)]
pub struct RenderTemplate {
    /// All 44 setup calls in capture order (the binding carrier).
    pub calls: Vec<CapCall>,
    /// The single TRAP0 submit.
    pub trap: CapTrap,
    /// All 39 decoded `NEW_RESOURCE` calls in creation order.
    pub resources: Vec<TemplateResource>,
    /// All 26 kind-1 memory regions in capture order (classified).
    pub regions: Vec<TemplateRegion>,
    /// The two trap-aux descriptor blocks (kind 2).
    pub trap_aux: Vec<CapMemory>,
    /// The expected-output word (kind 3).
    pub expected: CapMemory,
    /// Notification-queue VA learned from the `SEL_NOTIF_QUEUE` reply.
    pub notif_va: u64,
    /// Shared-memory VAs learned from the two `SEL_SHMEM` replies.
    pub shmem_vas: Vec<u64>,
}

impl RenderTemplate {
    /// Extract the template from a capture's raw bytes.
    pub fn from_capture(capture: &[u8]) -> Result<Self, TemplateError> {
        let events = cap::parse(capture).map_err(TemplateError::Cap)?;

        let mut calls = Vec::new();
        let mut trap: Option<CapTrap> = None;
        let mut raw_regions: Vec<CapMemory> = Vec::new();
        let mut trap_aux = Vec::new();
        let mut expected: Option<CapMemory> = None;
        for event in events {
            match event {
                CapEvent::Open(_) => {}
                CapEvent::Call(c) => calls.push(c),
                CapEvent::Trap(t) => {
                    if trap.replace(t).is_some() {
                        return Err(TemplateError::BadShape("multiple TRAP events"));
                    }
                }
                CapEvent::Memory(m) => match m.kind {
                    CAP_MEMORY_RESOURCE => raw_regions.push(m),
                    CAP_MEMORY_TRAP_AUX => trap_aux.push(m),
                    CAP_MEMORY_EXPECTED => {
                        if expected.replace(m).is_some() {
                            return Err(TemplateError::BadShape("multiple expected outputs"));
                        }
                    }
                    _ => {}
                },
            }
        }
        let trap = trap.ok_or(TemplateError::Missing("TRAP0 submit"))?;
        let expected = expected.ok_or(TemplateError::Missing("expected output"))?;

        let mut resources = Vec::new();
        let mut notif_va = 0u64;
        let mut shmem_vas = Vec::new();
        for (call_index, call) in calls.iter().enumerate() {
            match call.selector {
                SEL_NEW_RESOURCE => {
                    let request = NewResourceRequest::decode(&call.struct_in)
                        .ok_or(TemplateError::Missing("NEW_RESOURCE request body"))?;
                    let reply = NewResourceReply::decode(&call.cap_struct)
                        .ok_or(TemplateError::Missing("NEW_RESOURCE reply body"))?;
                    resources.push(TemplateResource {
                        call_index,
                        request,
                        reply,
                    });
                }
                SEL_NOTIF_QUEUE => {
                    notif_va = call
                        .cap_struct
                        .get(0..8)
                        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                        .ok_or(TemplateError::Missing("notification-queue reply"))?;
                }
                SEL_SHMEM => {
                    let va = call
                        .cap_struct
                        .get(0..8)
                        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                        .ok_or(TemplateError::Missing("shared-memory reply"))?;
                    shmem_vas.push(va);
                }
                _ => {}
            }
        }

        let mut regions = Vec::with_capacity(raw_regions.len());
        for mem in raw_regions {
            let eff = effective_len(&mem.data);
            let contains_expected = mem.address <= expected.address
                && expected.address < mem.address.saturating_add(mem.data.len() as u64);
            let role = if mem.address == notif_va {
                RegionRole::NotifQueue
            } else if shmem_vas.contains(&mem.address) {
                RegionRole::Shmem
            } else if let Some(res) = resources
                .iter()
                .find(|r| !r.request.is_child() && r.reply.gpu_va == mem.address)
            {
                classify_root(&res.request, &mem.data, contains_expected)
            } else {
                RegionRole::Unknown
            };
            regions.push(TemplateRegion {
                address: mem.address,
                size: mem.data.len(),
                effective_len: eff,
                role,
                data: mem.data,
            });
        }

        Ok(Self {
            calls,
            trap,
            resources,
            regions,
            trap_aux,
            expected,
            notif_va,
            shmem_vas,
        })
    }

    /// First region with the given role.
    pub fn region(&self, role: RegionRole) -> Option<&TemplateRegion> {
        self.regions.iter().find(|r| r.role == role)
    }

    /// Mutable access to the first region with the given role.
    pub fn region_mut(&mut self, role: RegionRole) -> Option<&mut TemplateRegion> {
        self.regions.iter_mut().find(|r| r.role == role)
    }

    /// All regions with the given role.
    pub fn regions_of(&self, role: RegionRole) -> Vec<&TemplateRegion> {
        self.regions.iter().filter(|r| r.role == role).collect()
    }

    /// Offset of the expected output inside its region (host heap).
    pub fn expected_offset(&self) -> Option<usize> {
        self.region(RegionRole::OutputHeap).and_then(|r| {
            let rel = self.expected.address.checked_sub(r.address)?;
            (rel < r.data.len() as u64).then_some(rel as usize)
        })
    }

    /// Replace a region's payload with `bytes`: the region is zero-filled
    /// and `bytes` is copied at its start. Errors when `bytes` does not
    /// fit in the region (the allocation size is fixed by the template)
    /// or when no region has `address`.
    pub fn replace_payload(&mut self, address: u64, bytes: &[u8]) -> Result<(), TemplateError> {
        let region = self
            .regions
            .iter_mut()
            .find(|r| r.address == address)
            .ok_or(TemplateError::Missing("target region"))?;
        if bytes.len() > region.size {
            return Err(TemplateError::BadShape("payload exceeds region size"));
        }
        region.data.fill(0);
        region.data[..bytes.len()].copy_from_slice(bytes);
        region.effective_len = effective_len(&region.data);
        Ok(())
    }

    /// Method-1 geometry rewrite: replace the three clip-space vertex
    /// positions (`xy` f32 pairs at [`HEAP_VERTEX_OFFSET`] inside the
    /// [`RegionRole::OutputHeap`] region). The captured fullscreen triangle
    /// is `[-1,-1, 3,-1, -1,3]`.
    pub fn set_heap_vertices(&mut self, vertices: [[f32; 2]; 3]) -> Result<(), TemplateError> {
        let region = self
            .region(RegionRole::OutputHeap)
            .ok_or(TemplateError::Missing("OutputHeap"))?;
        let address = region.address;
        let mut bytes = [0u8; 24];
        for (i, v) in vertices.iter().enumerate() {
            bytes[8 * i..8 * i + 4].copy_from_slice(&v[0].to_le_bytes());
            bytes[8 * i + 4..8 * i + 8].copy_from_slice(&v[1].to_le_bytes());
        }
        self.patch_bytes(address, HEAP_VERTEX_OFFSET, &bytes)
    }

    /// Rewrite a byte range inside a region (in-place, does not change the
    /// region's effective length beyond what the bytes imply).
    pub fn patch_bytes(
        &mut self,
        address: u64,
        offset: usize,
        bytes: &[u8],
    ) -> Result<(), TemplateError> {
        let region = self
            .regions
            .iter_mut()
            .find(|r| r.address == address)
            .ok_or(TemplateError::Missing("target region"))?;
        if offset + bytes.len() > region.size {
            return Err(TemplateError::BadShape("patch exceeds region size"));
        }
        region.data[offset..offset + bytes.len()].copy_from_slice(bytes);
        region.effective_len = effective_len(&region.data);
        Ok(())
    }

    /// Author the render-target dimensions (the W/H u32 pair of the live
    /// surface record in the second shmem directory). Fails closed unless
    /// the record tag matches the proven capture layout. GPU-proven: the
    /// re-rendered extent follows W/H (4x4 fcoord gradient, NOTES
    /// 2026-12-30).
    pub fn set_rt_size(&mut self, w: u32, h: u32) -> Result<(), TemplateError> {
        let va = *self
            .shmem_vas
            .get(1)
            .ok_or(TemplateError::Missing("second shmem (RT directory)"))?;
        let region = self
            .regions
            .iter()
            .find(|r| r.address == va)
            .ok_or(TemplateError::Missing("RT directory region"))?;
        if region.data.len() < SHMEM2_RT_DIMS_H + 4
            || region.data[SHMEM2_RT_RECORD_TAG_AT..SHMEM2_RT_RECORD_TAG_AT + 4]
                != SHMEM2_RT_RECORD_TAG
        {
            return Err(TemplateError::BadShape(
                "shmem#2 RT surface record tag mismatch at +0x604",
            ));
        }
        self.patch_bytes(va, SHMEM2_RT_DIMS_W, &w.to_le_bytes())?;
        self.patch_bytes(va, SHMEM2_RT_DIMS_H, &h.to_le_bytes())
    }

    /// Author the render pass clear color (float4 R,G,B,A at the LIVE copy
    /// in the PipelineState region). GPU-proven (green background frame).
    pub fn set_clear_color(
        &mut self,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> Result<(), TemplateError> {
        let region = self
            .region(RegionRole::PipelineState)
            .ok_or(TemplateError::Missing("PipelineState"))?;
        let address = region.address;
        // Fail closed on the capture's proven clear (0,0,0,1): the alpha
        // float must be 1.0 before we rewrite the record.
        let alpha_at = PIPELINE_CLEAR_COLOR + 12;
        if region.data.len() < alpha_at + 4 {
            return Err(TemplateError::BadShape("PipelineState too small"));
        }
        let cur_a = f32::from_le_bytes(
            region.data[alpha_at..alpha_at + 4].try_into().unwrap(),
        );
        if cur_a != 1.0 {
            return Err(TemplateError::BadShape(
                "PipelineState clear alpha != 1.0 (not the proven layout)",
            ));
        }
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&r.to_le_bytes());
        bytes[4..8].copy_from_slice(&g.to_le_bytes());
        bytes[8..12].copy_from_slice(&b.to_le_bytes());
        bytes[12..16].copy_from_slice(&a.to_le_bytes());
        self.patch_bytes(address, PIPELINE_CLEAR_COLOR, &bytes)
    }

    /// Author the surface pixel format (the byte at PipelineState+0x622).
    /// Fails closed unless the current byte is one of the two observed
    /// values. GPU-proven: 0xc6->0xe4 swapped the rendered channel order
    /// (red fragment -> blue).
    pub fn set_pixel_format(&mut self, fmt: PixelFormat) -> Result<(), TemplateError> {
        let region = self
            .region(RegionRole::PipelineState)
            .ok_or(TemplateError::Missing("PipelineState"))?;
        let address = region.address;
        let cur = region
            .data
            .get(PIPELINE_PIXEL_FORMAT)
            .copied()
            .ok_or(TemplateError::BadShape(
                "PipelineState too small for the format byte",
            ))?;
        if cur != PIXEL_FORMAT_BGRA8_UNORM && cur != PIXEL_FORMAT_RGBA8_UNORM {
            return Err(TemplateError::BadShape(
                "unexpected pixel format byte at PipelineState+0x622",
            ));
        }
        self.patch_bytes(address, PIPELINE_PIXEL_FORMAT, &[fmt.byte()])
    }

    /// GPU-memory ranges that payloads must not reference: every root
    /// `NEW_RESOURCE` VA (`base..base+size`), the notification queue and
    /// the two shared-memory allocations.
    pub fn bound_ranges(&self) -> Vec<(u64, u64)> {
        let mut ranges: Vec<(u64, u64)> = self
            .resources
            .iter()
            .filter(|r| !r.request.is_child() && r.reply.gpu_va != 0)
            .map(|r| (r.reply.gpu_va, r.reply.gpu_va + r.reply.size))
            .collect();
        if self.notif_va != 0 {
            ranges.push((self.notif_va, self.notif_va + 0x4000));
        }
        for &va in &self.shmem_vas {
            if va != 0 {
                ranges.push((va, va + 0x4000));
            }
        }
        ranges
    }

    /// Scan every resource region for a 64-bit value inside any bound
    /// range (4-byte stride). Returns `(region address, offset, value)`.
    /// The captured template must yield an empty list: resource bindings
    /// live in kext-internal tables built from the setup calls, not in
    /// captured memory.
    pub fn cross_region_va_refs(&self) -> Vec<(u64, usize, u64)> {
        let ranges = self.bound_ranges();
        let in_range = |v: u64| ranges.iter().any(|&(lo, hi)| lo <= v && v < hi);
        let mut hits = Vec::new();
        for region in &self.regions {
            let d = &region.data;
            let mut off = 0;
            while off + 8 <= d.len() {
                let v = u64::from_le_bytes(d[off..off + 8].try_into().unwrap());
                if in_range(v) {
                    hits.push((region.address, off, v));
                }
                off += 4;
            }
        }
        hits
    }

    /// Rebuild the capture event list from the template (calls, resource
    /// regions, trap-aux blocks, TRAP0, expected output — the exact order
    /// the native replay consumes). Rewritten payload bytes are carried
    /// in the returned `Memory` events.
    pub fn to_events(&self) -> Vec<CapEvent> {
        let mut events = Vec::new();
        for call in &self.calls {
            events.push(CapEvent::Call(call.clone()));
        }
        for region in &self.regions {
            events.push(CapEvent::Memory(CapMemory {
                kind: CAP_MEMORY_RESOURCE,
                address: region.address,
                data: region.data.clone(),
            }));
        }
        for aux in &self.trap_aux {
            events.push(CapEvent::Memory(aux.clone()));
        }
        events.push(CapEvent::Trap(self.trap.clone()));
        events.push(CapEvent::Memory(self.expected.clone()));
        events
    }

    /// [`Self::to_events`] without the `CAP_MEMORY_EXPECTED` event — the
    /// event list for a rewritten payload whose output the caller inspects
    /// directly (see [`crate::render_session::RenderSession::execute_events`]).
    pub fn events_without_expected(&self) -> Vec<CapEvent> {
        self.to_events()
            .into_iter()
            .filter(|e| !matches!(e, CapEvent::Memory(m) if m.kind == cap::CAP_MEMORY_EXPECTED))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RegionRole::*;

    fn triangle_capture() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        );
        std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    fn template() -> RenderTemplate {
        RenderTemplate::from_capture(&triangle_capture()).expect("extract template")
    }

    /// The pinned template shape: 44 calls (39 NEW_RESOURCE + queue
    /// create/notif/finalize + 2 shmem), 26 resource regions, 2 trap-aux
    /// descriptors, 1 expected output, 1 TRAP0.
    #[test]
    fn template_shape_is_pinned() {
        let t = template();
        assert_eq!(t.calls.len(), 44, "setup calls");
        assert_eq!(t.resources.len(), 39, "NEW_RESOURCE calls");
        assert_eq!(
            t.resources.iter().filter(|r| r.request.is_child()).count(),
            16,
            "child views"
        );
        assert_eq!(
            t.resources.iter().filter(|r| !r.request.is_child()).count(),
            23
        );
        assert_eq!(t.regions.len(), 26, "kind-1 resource regions");
        assert_eq!(t.trap_aux.len(), 2, "trap-aux descriptors");
        assert_eq!(t.expected.address, 0x104d30290);
        assert_eq!(t.expected.data, EXPECTED_PIXEL);
        assert_eq!(t.trap.p1, 1);
        assert_eq!(t.trap.p2, 64);
        assert_eq!(t.trap.p4 - t.trap.p3, 0x84);
    }

    /// Every captured NEW_RESOURCE request decodes and re-encodes
    /// byte-identically; the constants hold across all 39 requests.
    #[test]
    fn new_resource_request_round_trips_byte_identical() {
        let t = template();
        for res in &t.resources {
            let raw = &t.calls[res.call_index].struct_in;
            assert_eq!(raw.len(), NEW_RESOURCE_IN_LEN);
            let decoded = NewResourceRequest::decode(raw).expect("decode request");
            assert_eq!(&decoded.encode()[..], &raw[..], "call #{}", res.call_index);
            assert_eq!(decoded.one_0c, NR_ONE_0C);
            assert_eq!(decoded.flags_10, NR_FLAGS_10);
            assert_eq!(
                decoded.is_child(),
                res.call_index != 0 && matches!(decoded.type_code, 0x0c30),
                "child flag matches view type (call #{})",
                res.call_index
            );
        }
        // Spot pins for the decoded fields.
        let r0 = &t.resources[0];
        assert_eq!(
            (r0.request.type_code, r0.request.size),
            (TYPE_PROGRAM, 0x10000)
        );
        assert_eq!(r0.request.config, 0x1808_0000_00);
        assert_eq!(t.resources[1].request.type_code, TYPE_HEAP);
        assert_eq!(t.resources[1].request.mark_30, NR_MARK_OWNER);
        assert_eq!(t.resources[2].request.child_offset(), 0);
        assert_eq!(t.resources[2].request.parent_va, 0x104d30000);
        let s = t.resources.iter().find(|r| r.call_index == 5).unwrap();
        assert!(s.request.is_child());
        assert_eq!(s.request.child_offset(), 0x200);
        assert_eq!(s.request.parent_id, 2);
        let long = t.resources.iter().find(|r| r.call_index == 33).unwrap();
        assert_eq!(
            (long.request.type_code, long.request.size),
            (TYPE_BUFFER, 0x8000)
        );
    }

    /// Replies decode: 1-based creation ids, roots carry a GPU VA and
    /// size, child views have no VA and `reply.tail == parent.size - offset`.
    #[test]
    fn new_resource_reply_decodes_and_child_views_are_consistent() {
        let t = template();
        let mut ids: Vec<u32> = t.resources.iter().map(|r| r.reply.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=39).collect::<Vec<u32>>(), "ids are 1..=39");
        for res in &t.resources {
            let raw = &t.calls[res.call_index].cap_struct;
            assert_eq!(raw.len(), NEW_RESOURCE_OUT_LEN);
            if res.request.is_child() {
                assert_eq!(res.reply.gpu_va, 0, "child view has no VA");
                let parent = t
                    .resources
                    .iter()
                    .find(|p| !p.request.is_child() && p.reply.id as u64 == res.request.parent_id)
                    .expect("parent resource");
                assert_eq!(res.request.parent_va, parent.reply.gpu_va);
                let offset = res.request.child_offset();
                assert_eq!(
                    res.reply.tail,
                    parent.reply.size - offset,
                    "tail = parent size - offset (call #{})",
                    res.call_index
                );
            } else {
                assert_ne!(res.reply.gpu_va, 0, "root has a GPU VA");
                assert_eq!(res.reply.tail, res.reply.size);
            }
        }
    }

    /// Roles cover all 26 regions with the pinned distribution and
    /// content signatures.
    #[test]
    fn region_roles_and_signatures() {
        let t = template();
        let count = |role: RegionRole| t.regions_of(role).len();
        assert_eq!(count(ProgramBlob), 2);
        assert_eq!(count(MetadataTable), 2);
        assert_eq!(count(OutputHeap), 1);
        assert_eq!(count(EmptyHeap), 1);
        assert_eq!(count(VertexData), 1);
        assert_eq!(count(PipelineState), 1);
        assert_eq!(count(StreamShort), 1);
        assert_eq!(count(StreamLong), 1);
        assert_eq!(count(UniformBlock), 1);
        assert_eq!(count(ScratchPool), 6);
        assert_eq!(count(PoolBuffer), 6);
        assert_eq!(count(NotifQueue), 1);
        assert_eq!(count(Shmem), 2);
        assert_eq!(count(Unknown), 0);
        assert_eq!(t.regions.len(), 26);

        // Streams: 11 05 header and the pinned effective lengths.
        let short = t.region(StreamShort).unwrap();
        let long = t.region(StreamLong).unwrap();
        assert_eq!(&short.data[..2], &STREAM_HEAD);
        assert_eq!(&long.data[..2], &STREAM_HEAD);
        assert_eq!(short.effective_len, STREAM_SHORT_EFFECTIVE_LEN);
        assert_eq!(long.effective_len, STREAM_LONG_EFFECTIVE_LEN);
        assert_eq!(short.address, 0x104dc4000);
        assert_eq!(long.address, 0x104dcc000);

        // Output heap: the expected pixel sits at +0x290, pre-render zero.
        let out = t.region(OutputHeap).unwrap();
        assert_eq!(out.address, 0x104d30000);
        assert_eq!(t.expected_offset(), Some(OUTPUT_OFFSET_IN_HEAP));
        assert_eq!(
            &out.data[OUTPUT_OFFSET_IN_HEAP..OUTPUT_OFFSET_IN_HEAP + 4],
            &[0, 0, 0, 0]
        );

        // Heap child #09: the fullscreen triangle vertex positions.
        let verts: Vec<f32> = (0..6)
            .map(|i| f32_at(&out.data, HEAP_VERTEX_OFFSET + 4 * i).unwrap())
            .collect();
        assert_eq!(verts.as_slice(), &HEAP_VERTEX_POSITIONS);

        // Vertex data buffer: 0.5/0.5 f32 at +0x40.
        let vd = t.region(VertexData).unwrap();
        assert_eq!(vd.address, 0x104db4000);
        assert_eq!(f32_at(&vd.data, 0x40), Some(0.5));
        assert_eq!(f32_at(&vd.data, 0x44), Some(0.5));

        // Uniform block {8, 8, 0, 1.0f}.
        let ub = t.region(UniformBlock).unwrap();
        assert_eq!(ub.address, 0x10f90c000);
        assert_eq!(ub.effective_len, 16);
        assert_eq!(f32_at(&ub.data, 0x0c), Some(1.0));

        // Pipeline state signature.
        let ps = t.region(PipelineState).unwrap();
        assert_eq!(
            (
                u32_at(&ps.data, 0),
                u32_at(&ps.data, 4),
                u32_at(&ps.data, 8),
                u32_at(&ps.data, 12)
            ),
            (
                Some(0x0010_0020),
                Some(0x100),
                Some(0x0010_0120),
                Some(0x100)
            )
        );

        // Program blobs and record tables.
        let blobs = t.regions_of(ProgramBlob);
        let mut heads: Vec<u32> = blobs.iter().map(|r| u32_at(&r.data, 0).unwrap()).collect();
        heads.sort_unstable();
        assert_eq!(heads, vec![0x640, 0x69880]);
        let tables = t.regions_of(MetadataTable);
        let mut heads: Vec<u32> = tables.iter().map(|r| u32_at(&r.data, 0).unwrap()).collect();
        heads.sort_unstable();
        assert_eq!(heads, vec![0x40, 0x80]);

        // Empty heap is all zero and owns a child view at its base.
        let empty = t.region(EmptyHeap).unwrap();
        assert_eq!(empty.address, 0x104d74000);
        assert_eq!(empty.effective_len, 0);
        assert!(
            t.resources
                .iter()
                .any(|r| r.request.is_child() && r.request.parent_va == empty.address)
        );
    }

    /// The no-VA invariant: no captured resource region contains a 64-bit
    /// value pointing into another bound GPU range (all 26 regions,
    /// 4-byte stride). Bindings live in kext-internal tables built from
    /// the setup calls.
    #[test]
    fn captured_regions_hold_no_cross_region_va_refs() {
        let t = template();
        assert_eq!(
            t.bound_ranges().len(),
            26,
            "23 root resources + notif + 2 shmem"
        );
        let hits = t.cross_region_va_refs();
        assert!(
            hits.is_empty(),
            "expected no 64-bit cross-region VA references, got {hits:?}"
        );
    }

    /// Method-1 rewrite round-trip: rewrite the long render stream and
    /// the heap vertex positions, emit the patched events, re-extract the
    /// template and check the payload changed while every structural
    /// binding invariant held.
    #[test]
    fn template_rewrite_round_trips() {
        let mut t = template();
        let long_addr = t.region(StreamLong).unwrap().address;
        let mut stream = vec![0u8; STREAM_LONG_EFFECTIVE_LEN];
        stream[..2].copy_from_slice(&STREAM_HEAD);
        stream[0x20..0x28].copy_from_slice(&[0x11, 0x03, 0, 0, 0, 0, 0x21, 0x02]);
        stream[STREAM_LONG_EFFECTIVE_LEN - 1] = 0x10; // keep the pinned effective length
        t.replace_payload(long_addr, &stream).unwrap();
        assert_eq!(
            t.region(StreamLong).unwrap().effective_len,
            STREAM_LONG_EFFECTIVE_LEN
        );
        assert!(
            t.region(StreamLong).unwrap().data[STREAM_LONG_EFFECTIVE_LEN..]
                .iter()
                .all(|&b| b == 0)
        );

        let mut verts = [0u8; 24];
        for (i, v) in [0.25f32, 0.25, 0.75, 0.25, 0.5, 0.75].iter().enumerate() {
            verts[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        t.patch_bytes(0x104d30000, HEAP_VERTEX_OFFSET, &verts)
            .unwrap();

        // The patched template still reports the expected output at +0x290.
        assert_eq!(t.expected_offset(), Some(OUTPUT_OFFSET_IN_HEAP));

        // Re-encode the capture events and re-extract.
        let events = t.to_events();
        let n_calls = events
            .iter()
            .filter(|e| matches!(e, CapEvent::Call(_)))
            .count();
        assert_eq!(n_calls, 44);
        // Build a capture binary from the events by hand: parse() expects
        // the AGXC header; instead re-extract through a tiny event-seeded
        // path: serialize events back to capture bytes.
        let bytes = encode_events(&events);
        let t2 = RenderTemplate::from_capture(&bytes).expect("re-extract");
        assert_eq!(t2.calls.len(), 44);
        assert_eq!(
            t2.region(StreamLong).unwrap().effective_len,
            STREAM_LONG_EFFECTIVE_LEN
        );
        assert_eq!(
            &t2.region(StreamLong).unwrap().data[0x20..0x28],
            &[0x11, 0x03, 0, 0, 0, 0, 0x21, 0x02]
        );
        let got: Vec<f32> = (0..6)
            .map(|i| {
                f32_at(
                    &t2.region(OutputHeap).unwrap().data,
                    HEAP_VERTEX_OFFSET + 4 * i,
                )
                .unwrap()
            })
            .collect();
        assert_eq!(got, vec![0.25, 0.25, 0.75, 0.25, 0.5, 0.75]);
        assert!(t2.cross_region_va_refs().is_empty());
    }

    /// Reject a payload that exceeds the fixed allocation size.
    #[test]
    fn replace_payload_rejects_overflow() {
        let mut t = template();
        let addr = t.region(UniformBlock).unwrap().address;
        let too_big = vec![0u8; 0x100001];
        assert!(matches!(
            t.replace_payload(addr, &too_big),
            Err(TemplateError::BadShape(_))
        ));
        assert!(matches!(
            t.replace_payload(0xdead_beef, &[1]),
            Err(TemplateError::Missing(_))
        ));
    }

    /// Authored RT size / clear color / pixel format (the GPU-proven
    /// carriers of NOTES 2026-12-30) roundtrip through the template and
    /// survive capture re-serialization (the replay path).
    #[test]
    fn authored_render_parameters_roundtrip() {
        let mut t = template();

        // Baseline: the shmem#2 surface record carries 8x8.
        let shmem2_addr = t.shmem_vas[1];
        let shmem2 = t
            .regions
            .iter()
            .find(|r| r.address == shmem2_addr)
            .expect("shmem#2 region");
        assert_eq!(
            &shmem2.data[SHMEM2_RT_RECORD_TAG_AT..SHMEM2_RT_RECORD_TAG_AT + 4],
            &SHMEM2_RT_RECORD_TAG
        );
        assert_eq!(
            u32::from_le_bytes(shmem2.data[SHMEM2_RT_DIMS_W..SHMEM2_RT_DIMS_W + 4].try_into().unwrap()),
            8
        );
        // PipelineState baseline: clear alpha 1.0, format BGRA8.
        let ps = t.region(PipelineState).expect("PipelineState region");
        assert_eq!(f32_at(&ps.data, PIPELINE_CLEAR_COLOR + 12).unwrap(), 1.0);
        assert_eq!(ps.data[PIPELINE_PIXEL_FORMAT], PIXEL_FORMAT_BGRA8_UNORM);

        t.set_rt_size(16, 9).unwrap();
        t.set_clear_color(0.25, 0.5, 0.75, 1.0).unwrap();
        t.set_pixel_format(PixelFormat::Rgba8Unorm).unwrap();

        let shmem2 = t
            .regions
            .iter()
            .find(|r| r.address == shmem2_addr)
            .unwrap();
        assert_eq!(
            &shmem2.data[SHMEM2_RT_DIMS_W..SHMEM2_RT_DIMS_W + 4],
            &16u32.to_le_bytes()
        );
        assert_eq!(
            &shmem2.data[SHMEM2_RT_DIMS_H..SHMEM2_RT_DIMS_H + 4],
            &9u32.to_le_bytes()
        );
        let ps = t.region(PipelineState).unwrap();
        let clear: Vec<f32> = (0..4)
            .map(|i| f32_at(&ps.data, PIPELINE_CLEAR_COLOR + 4 * i).unwrap())
            .collect();
        assert_eq!(clear, vec![0.25, 0.5, 0.75, 1.0]);
        assert_eq!(ps.data[PIPELINE_PIXEL_FORMAT], PIXEL_FORMAT_RGBA8_UNORM);

        // Survives capture re-serialization into a fresh template.
        let events = t.to_events();
        let bytes = encode_events(&events);
        let t2 = RenderTemplate::from_capture(&bytes).expect("re-extract");
        let shmem2b = t2
            .regions
            .iter()
            .find(|r| r.address == shmem2_addr)
            .unwrap();
        assert_eq!(
            &shmem2b.data[SHMEM2_RT_DIMS_W..SHMEM2_RT_DIMS_W + 4],
            &16u32.to_le_bytes()
        );
        let psb = t2.region(PipelineState).unwrap();
        assert_eq!(f32_at(&psb.data, PIPELINE_CLEAR_COLOR).unwrap(), 0.25);
        assert_eq!(f32_at(&psb.data, PIPELINE_CLEAR_COLOR + 8).unwrap(), 0.75);
        assert_eq!(psb.data[PIPELINE_PIXEL_FORMAT], PIXEL_FORMAT_RGBA8_UNORM);
    }

    /// Minimal AGXC capture writer for the round-trip test (mirrors the
    /// parser in `cap.rs`: header + typed events).
    fn encode_events(events: &[CapEvent]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&cap::CAP_MAGIC.to_le_bytes());
        out.extend_from_slice(&cap::CAP_VERSION.to_le_bytes());
        out.extend_from_slice(&(events.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for event in events {
            match event {
                CapEvent::Open(_) => {}
                CapEvent::Call(c) => {
                    out.push(cap::CAP_CALL);
                    out.extend_from_slice(&[0, 0, 0]);
                    out.extend_from_slice(&c.conn.to_le_bytes());
                    out.extend_from_slice(&c.selector.to_le_bytes());
                    out.extend_from_slice(&(c.scal_in.len() as u32).to_le_bytes());
                    out.extend_from_slice(&(c.struct_in.len() as u32).to_le_bytes());
                    for s in &c.scal_in {
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                    out.extend_from_slice(&c.struct_in);
                    out.extend_from_slice(&c.rc.to_le_bytes());
                    out.extend_from_slice(&(c.cap_scalars.len() as u32).to_le_bytes());
                    out.extend_from_slice(&(c.cap_struct.len() as u32).to_le_bytes());
                    for s in &c.cap_scalars {
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                    out.extend_from_slice(&c.cap_struct);
                }
                CapEvent::Trap(t) => {
                    out.push(cap::CAP_TRAP);
                    out.extend_from_slice(&[0, 0, 0]);
                    out.extend_from_slice(&t.conn.to_le_bytes());
                    out.extend_from_slice(&t.trap_idx.to_le_bytes());
                    out.extend_from_slice(&[0; 4]);
                    out.extend_from_slice(&t.p1.to_le_bytes());
                    out.extend_from_slice(&t.p2.to_le_bytes());
                    out.extend_from_slice(&t.p3.to_le_bytes());
                    out.extend_from_slice(&t.p4.to_le_bytes());
                    out.extend_from_slice(&(t.snap.len() as u32).to_le_bytes());
                    out.extend_from_slice(&[0; 4]);
                    out.extend_from_slice(&t.snap);
                    out.extend_from_slice(&t.expected_rc.to_le_bytes());
                }
                CapEvent::Memory(m) => {
                    out.push(cap::CAP_MEMORY);
                    out.push(m.kind);
                    out.extend_from_slice(&0u16.to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&m.address.to_le_bytes());
                    out.extend_from_slice(&(m.data.len() as u64).to_le_bytes());
                    out.extend_from_slice(&m.data);
                }
            }
        }
        out
    }
}
