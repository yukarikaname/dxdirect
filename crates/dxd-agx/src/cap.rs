//! Parser for the AGX IOKit capture format (`capture.bin`, magic "AGXC").
//!
//! The format is the one applegpu's `iokit_capture` tooling emits (and the
//! one `refs/applegpu-m6-*.cap` / `refs/tri_m6.cap` use): a 16-byte header
//! followed by a stream of typed events — device open, selector calls,
//! TRAP submits and CPU-visible memory regions. This module decodes them
//! into Rust structs plus the [`AddrMap`] the replay needs to relocate
//! captured GPU VAs onto the live connection's assignments.
//!
//! Event layouts (little-endian, from the capture tooling's format spec):
//!   header        "<4I"   magic, version, count, pad
//!   OPEN   (1)    "<B3xIiI"   type, pad, client_type, rc, conn
//!   CALL   (2)    "<B3xIIII"  type, pad, conn, selector, scalar_in_cnt,
//!                  struct_in_sz; then scalars (u64×n), struct_in;
//!                  tail "<i2I" rc, scalar_out_cnt, struct_out_sz;
//!                  then cap_scalars (u64×n), cap_struct
//!   TRAP   (3)    "<B3xII4xQQQQI4x" type, pad, conn, trap_idx, pad,
//!                  p1, p2, p3, p4, snap_sz, pad; then snap; tail "<i" rc
//!   MEMORY (4)    "<BBHIQQ" type, kind, flags, pad, address, size; then data
//!
//! Memory kinds: 1 = resource region, 2 = trap-aux descriptor, 3 = expected
//! output. This parser is pure (no IOKit); the replay lives in
//! [`crate::render_session`].

/// "AGXC" little-endian.
pub const CAP_MAGIC: u32 = 0x4358_4741;
pub const CAP_VERSION: u32 = 2;

pub const CAP_OPEN: u8 = 1;
pub const CAP_CALL: u8 = 2;
pub const CAP_TRAP: u8 = 3;
pub const CAP_MEMORY: u8 = 4;

pub const CAP_MEMORY_RESOURCE: u8 = 1;
pub const CAP_MEMORY_TRAP_AUX: u8 = 2;
pub const CAP_MEMORY_EXPECTED: u8 = 3;

/// Selector ids the replay special-cases.
pub const SEL_NEW_RESOURCE: u32 = 0x09;
pub const SEL_QUEUE_CREATE: u32 = 0x07;
pub const SEL_NOTIF_QUEUE: u32 = 0x10;
pub const SEL_QUEUE_FINALIZE: u32 = 0x1c;
pub const SEL_SHMEM: u32 = 0x0e;

#[derive(Debug, Clone)]
pub struct CapOpen {
    pub client_type: u32,
    pub rc: i32,
    pub conn: u32,
}

#[derive(Debug, Clone)]
pub struct CapCall {
    pub conn: u32,
    pub selector: u32,
    pub scal_in: Vec<u64>,
    pub struct_in: Vec<u8>,
    pub rc: i32,
    pub scalar_out_cnt: u32,
    pub struct_out_sz: u32,
    pub cap_scalars: Vec<u64>,
    pub cap_struct: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CapTrap {
    pub conn: u32,
    pub trap_idx: u32,
    pub p1: u64,
    pub p2: u64,
    pub p3: u64,
    pub p4: u64,
    pub snap: Vec<u8>,
    pub expected_rc: i32,
}

#[derive(Debug, Clone)]
pub struct CapMemory {
    pub kind: u8,
    pub address: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum CapEvent {
    Open(CapOpen),
    Call(CapCall),
    Trap(CapTrap),
    Memory(CapMemory),
}

#[derive(Debug)]
pub enum CapError {
    BadMagic(u32),
    UnsupportedVersion(u32),
    Truncated,
    BadType(u8),
}

impl std::fmt::Display for CapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadMagic(m) => write!(f, "bad capture magic 0x{m:08x}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported capture version {v}"),
            Self::Truncated => write!(f, "capture truncated"),
            Self::BadType(t) => write!(f, "bad capture event type {t}"),
        }
    }
}

impl std::error::Error for CapError {}

struct Reader<'a> {
    data: &'a [u8],
    off: usize,
}

impl<'a> Reader<'a> {
    fn read(&mut self, n: usize) -> Result<&'a [u8], CapError> {
        if self.off + n > self.data.len() {
            return Err(CapError::Truncated);
        }
        let chunk = &self.data[self.off..self.off + n];
        self.off += n;
        Ok(chunk)
    }

    fn u8(&mut self) -> Result<u8, CapError> {
        Ok(self.read(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, CapError> {
        let b = self.read(2)?;
        Ok(u16::from_le_bytes(b.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, CapError> {
        let b = self.read(4)?;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    }

    fn i32(&mut self) -> Result<i32, CapError> {
        let b = self.read(4)?;
        Ok(i32::from_le_bytes(b.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, CapError> {
        let b = self.read(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }

    fn u64s(&mut self, n: usize) -> Result<Vec<u64>, CapError> {
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.u64()?);
        }
        Ok(v)
    }

    fn bytes(&mut self, n: usize) -> Result<Vec<u8>, CapError> {
        Ok(self.read(n)?.to_vec())
    }
}

/// Parse a whole capture into its event list.
pub fn parse(data: &[u8]) -> Result<Vec<CapEvent>, CapError> {
    let mut r = Reader { data, off: 0 };
    let magic = r.u32()?;
    if magic != CAP_MAGIC {
        return Err(CapError::BadMagic(magic));
    }
    let version = r.u32()?;
    if version != CAP_VERSION && version != 1 {
        return Err(CapError::UnsupportedVersion(version));
    }
    let _count = r.u32()?;
    let _pad = r.u32()?;

    let mut events = Vec::new();
    loop {
        if r.off >= data.len() {
            break;
        }
        let t = r.u8()?;
        match t {
            0 => break,
            CAP_OPEN => {
                r.read(3)?; // pad
                let client_type = r.u32()?;
                let rc = r.i32()?;
                let conn = r.u32()?;
                events.push(CapEvent::Open(CapOpen {
                    client_type,
                    rc,
                    conn,
                }));
            }
            CAP_CALL => {
                r.read(3)?; // pad
                let conn = r.u32()?;
                let selector = r.u32()?;
                let scalar_in_cnt = r.u32()? as usize;
                let struct_in_sz = r.u32()? as usize;
                let scal_in = r.u64s(scalar_in_cnt)?;
                let struct_in = r.bytes(struct_in_sz)?;
                let rc = r.i32()?;
                let scalar_out_cnt = r.u32()? as usize;
                let struct_out_sz = r.u32()? as usize;
                let cap_scalars = r.u64s(scalar_out_cnt)?;
                let cap_struct = r.bytes(struct_out_sz)?;
                events.push(CapEvent::Call(CapCall {
                    conn,
                    selector,
                    scal_in,
                    struct_in,
                    rc,
                    scalar_out_cnt: scalar_out_cnt as u32,
                    struct_out_sz: struct_out_sz as u32,
                    cap_scalars,
                    cap_struct,
                }));
            }
            CAP_TRAP => {
                r.read(3)?; // pad
                let conn = r.u32()?;
                let trap_idx = r.u32()?;
                r.read(4)?; // pad
                let p1 = r.u64()?;
                let p2 = r.u64()?;
                let p3 = r.u64()?;
                let p4 = r.u64()?;
                let snap_sz = r.u32()? as usize;
                r.read(4)?; // pad
                let snap = r.bytes(snap_sz)?;
                let expected_rc = r.i32()?;
                events.push(CapEvent::Trap(CapTrap {
                    conn,
                    trap_idx,
                    p1,
                    p2,
                    p3,
                    p4,
                    snap,
                    expected_rc,
                }));
            }
            CAP_MEMORY => {
                // "<BBHIQQ": type, kind, flags(u16), pad(u32), address,
                // size — 24-byte header.
                let kind = r.u8()?;
                let _flags = r.u16()?;
                let _pad = r.u32()?;
                let address = r.u64()?;
                let size = r.u64()? as usize;
                let data = r.bytes(size)?;
                events.push(CapEvent::Memory(CapMemory {
                    kind,
                    address,
                    data,
                }));
            }
            other => return Err(CapError::BadType(other)),
        }
    }
    Ok(events)
}

/// Learned captured-VA -> live-VA relocations. The kext assigns fresh GPU
/// VAs on resource creation; the replay learns old->new from the call
/// responses and patches every captured pointer (call structs, memory
/// targets, trap descriptors) before use.
#[derive(Debug, Default)]
pub struct AddrMap {
    maps: Vec<(u64, u64)>,
    ranges: Vec<(u64, u64, u64)>,
}

impl AddrMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, old: u64, new: u64) -> bool {
        if old == 0 || new == 0 {
            return false;
        }
        if let Some(slot) = self.maps.iter_mut().find(|(o, _)| *o == old) {
            if slot.1 == new {
                return false;
            }
            slot.1 = new;
            return true;
        }
        self.maps.push((old, new));
        true
    }

    pub fn add_range(&mut self, old: u64, new: u64, size: u64) -> bool {
        if old == 0 || new == 0 || size == 0 {
            return false;
        }
        let learned = self.add(old, new);
        if !self
            .ranges
            .iter()
            .any(|&(o, n, s)| o == old && n == new && s == size)
        {
            self.ranges.push((old, new, size));
            return true;
        }
        learned
    }

    pub fn remap(&self, value: u64) -> u64 {
        if let Some((_, new)) = self.maps.iter().find(|(o, _)| *o == value) {
            return *new;
        }
        for &(old, new, size) in &self.ranges {
            if old <= value && value < old + size {
                return new + (value - old);
            }
        }
        value
    }

    pub fn contains(&self, value: u64) -> bool {
        self.maps.iter().any(|(o, _)| *o == value)
            || self
                .ranges
                .iter()
                .any(|&(old, _, size)| old <= value && value < old + size)
    }

    /// Patch every u64 in `buf` through [`Self::remap`]; returns the
    /// `(offset, old, new)` patches applied.
    pub fn patch_u64_buf(&mut self, buf: &mut [u8]) -> Vec<(usize, u64, u64)> {
        let mut patched = Vec::new();
        let mut off = 0;
        while off + 8 <= buf.len() {
            let old = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
            let new = self.remap(old);
            if new != old {
                buf[off..off + 8].copy_from_slice(&new.to_le_bytes());
                patched.push((off, old, new));
            }
            off += 4; // the format walks u64 slots on a 4-byte stride
        }
        patched
    }

    /// Learn from a resource-creation response: the captured struct's VA
    /// fields (offsets 8 and 16) map to the live reply's, with the region
    /// size at captured offset 0x28.
    pub fn learn_resource_maps(&mut self, cap: &[u8], live: &[u8]) -> Vec<(u64, u64)> {
        if cap.len() < 24 || live.len() < 24 {
            return Vec::new();
        }
        let mut learned = Vec::new();
        let old = u64::from_le_bytes(cap[8..16].try_into().unwrap());
        let new = u64::from_le_bytes(live[8..16].try_into().unwrap());
        let size = if cap.len() >= 0x30 {
            u64::from_le_bytes(cap[0x28..0x30].try_into().unwrap())
        } else {
            0
        };
        if self.add_range(old, new, size) {
            learned.push((old, new));
        }
        let old = u64::from_le_bytes(cap[16..24].try_into().unwrap());
        let new = u64::from_le_bytes(live[16..24].try_into().unwrap());
        if self.add(old, new) {
            learned.push((old, new));
        }
        learned
    }

    /// Learn from a shared-memory / notification response: the VA at
    /// offset 0 maps to the live reply's, optionally over a fixed size.
    pub fn learn_shmem_maps(
        &mut self,
        cap: &[u8],
        live: &[u8],
        size: Option<u64>,
    ) -> Vec<(u64, u64)> {
        if cap.len() < 8 || live.len() < 8 {
            return Vec::new();
        }
        let old = u64::from_le_bytes(cap[0..8].try_into().unwrap());
        let new = u64::from_le_bytes(live[0..8].try_into().unwrap());
        match size {
            None => {
                if self.add(old, new) {
                    return vec![(old, new)];
                }
            }
            Some(s) => {
                if self.add_range(old, new, s) {
                    return vec![(old, new)];
                }
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addrmap_exact_and_range_remap() {
        let mut m = AddrMap::new();
        assert!(m.add(0x1000, 0x9000));
        assert_eq!(m.remap(0x1000), 0x9000);
        assert_eq!(m.remap(0x1008), 0x1008, "unmapped values pass through");
        assert!(m.add_range(0x2000, 0xA000, 0x100));
        assert_eq!(m.remap(0x2040), 0xA040);
        assert!(m.contains(0x20ff));
        assert!(!m.contains(0x3000));
    }

    #[test]
    fn patch_walks_four_byte_stride() {
        let mut m = AddrMap::new();
        m.add(0x1111_0000, 0x2222_0000);
        let mut buf = [0u8; 16];
        buf[0..8].copy_from_slice(&0x1111_0000u64.to_le_bytes());
        buf[8..16].copy_from_slice(&0u64.to_le_bytes());
        let patched = m.patch_u64_buf(&mut buf);
        assert_eq!(patched, vec![(0, 0x1111_0000, 0x2222_0000)]);
        assert_eq!(
            u64::from_le_bytes(buf[0..8].try_into().unwrap()),
            0x2222_0000
        );
    }

    #[test]
    fn resource_map_learning_reads_the_pinned_offsets() {
        let mut m = AddrMap::new();
        let mut cap = vec![0u8; 0x30];
        cap[8..16].copy_from_slice(&0x1000_0000u64.to_le_bytes());
        cap[16..24].copy_from_slice(&0x2000_0000u64.to_le_bytes());
        cap[0x28..0x30].copy_from_slice(&0x1000u64.to_le_bytes());
        let mut live = vec![0u8; 24];
        live[8..16].copy_from_slice(&0x5000_0000u64.to_le_bytes());
        live[16..24].copy_from_slice(&0x6000_0000u64.to_le_bytes());
        let learned = m.learn_resource_maps(&cap, &live);
        assert_eq!(learned.len(), 2);
        assert_eq!(m.remap(0x1000_0000), 0x5000_0000);
        assert_eq!(m.remap(0x1000_0800), 0x5000_0800, "range offset");
        assert_eq!(m.remap(0x2000_0000), 0x6000_0000);
    }
}
