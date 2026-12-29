//! Native render replay: dxdirect's own IOKit path renders a captured
//! G18G triangle (the M1 proof).
//!
//! This executes a parsed [`crate::cap`] capture (the `refs/tri_m6.cap`
//! G18G triangle) end to end through dxdirect's IOKit bindings — the same
//! primitives the proven compute replay ([`crate::native`]) uses:
//!
//!   1. open the AGX accelerator service (client type 0x100005);
//!   2. replay every captured selector call (NEW_RESOURCE / QUEUE_CREATE /
//!      NOTIF_QUEUE / QUEUE_FINALIZE / SHMEM), remapping captured pointers
//!      through the [`AddrMap`] and learning the kext's fresh GPU-VA
//!      assignments from each response;
//!   3. restore the captured resource memory regions into their live
//!      (CPU-writable) mappings;
//!   4. allocate the trap-aux descriptor blocks and ring the TRAP0 submit
//!      with the snap + work-submit envelope;
//!   5. poll the captured expected-output word for the rendered pixels.
//!
//! The render command stream is NOT in the capture: the kext rebuilds the
//! execution records from the setup sequence (see
//! `backends/agx/NOTES-macos27-G18.md`, "the render setup sequence IS the
//! program"). Reproducing that sequence — resource set + queue + TRAP0
//! envelope — is therefore the whole render submission, and this module is
//! the first time dxdirect's own code (not applegpu's Python) drives it.
//!
//! macOS-only (IOKit). The capture parser ([`crate::cap`]) is portable.

use crate::cap::{
    self, AddrMap, CAP_MEMORY_EXPECTED, CAP_MEMORY_RESOURCE, CAP_MEMORY_TRAP_AUX, CapCall,
    CapEvent, CapMemory, CapTrap, SEL_NEW_RESOURCE, SEL_NOTIF_QUEUE, SEL_QUEUE_CREATE, SEL_SHMEM,
};
use crate::ffi;
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// AGX user-client type (the one Metal opens; A5omics/agx-research).
pub const AGX_CLIENT_TYPE: u32 = 0x100005;
/// Expected-output poll budget (the reference replay uses 5 s).
const EXPECTED_TIMEOUT: Duration = Duration::from_secs(5);
/// Poll cadence: sparse (1 ms), never a busy poll.
const POLL_INTERVAL: Duration = Duration::from_millis(1);
/// Snap allocations carry this much slack past the 64-byte snap; the
/// kext fast path reads the descriptor block at `p4 = snap + p4_offset`
/// inside it (proven decorative — zeroed is fine).
const SNAP_SLACK: usize = 0x100;

#[derive(Debug)]
pub enum RenderError {
    /// No known AGX accelerator service resolved.
    NoService,
    /// The device is not a G18G chip; the captured render stream is
    /// G18G-only.
    UnsupportedChip(String),
    /// An IOKit call returned a non-zero kern_return.
    Iokit(&'static str, i32),
    /// The capture could not be parsed.
    Cap(cap::CapError),
    /// A memory region's captured address was never mapped by a response.
    Unmapped(u64),
    /// `posix_memalign` failed.
    Alloc,
    /// The TRAP0 submit returned an unexpected code.
    Trap(i32),
    /// The expected output never appeared within the poll budget.
    Timeout,
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoService => write!(f, "no AGX accelerator service found"),
            Self::UnsupportedChip(name) => write!(
                f,
                "service {name} is not a G18G chip: captured render replay is G18G-only"
            ),
            Self::Iokit(op, rc) => write!(f, "{op}: IOKit kern_return 0x{rc:x}"),
            Self::Cap(e) => write!(f, "capture: {e}"),
            Self::Unmapped(a) => write!(f, "unmapped memory address 0x{a:x}"),
            Self::Alloc => write!(f, "posix_memalign failed"),
            Self::Trap(rc) => write!(f, "trap0 submit: kern_return 0x{rc:x}"),
            Self::Timeout => write!(f, "expected output never appeared (timeout)"),
        }
    }
}

impl std::error::Error for RenderError {}

/// One live render replay: an open AGX connection, the learned address
/// map and the allocations the kext now references.
pub struct RenderSession {
    service: ffi::IoObject,
    conn: ffi::MachPort,
    addr_map: AddrMap,
    /// Aligned blocks the TRAP0 envelope points at; kept alive to Drop.
    allocations: Vec<*mut c_void>,
    /// Set when the expected output word matched the capture.
    pub rendered: bool,
    /// The observed expected-output bytes (for the caller to assert).
    pub observed: Vec<u8>,
}

impl RenderSession {
    /// Open the first resolvable AGX accelerator service (G18G required for
    /// the captured render replay; other chips fail closed).
    pub fn open() -> Result<Self, RenderError> {
        let opened = match crate::open_g18g_capture_agx(AGX_CLIENT_TYPE) {
            Ok(opened) => opened,
            Err(crate::OpenAgxError::NoService) => return Err(RenderError::NoService),
            Err(crate::OpenAgxError::UnsupportedChip(name)) => {
                return Err(RenderError::UnsupportedChip(name));
            }
        };
        Ok(Self {
            service: opened.service,
            conn: opened.conn,
            addr_map: AddrMap::new(),
            allocations: Vec::new(),
            rendered: false,
            observed: Vec::new(),
        })
    }

    /// Replay a parsed capture end to end. Returns true when the expected
    /// output matched (the triangle rendered).
    pub fn replay(&mut self, capture: &[u8]) -> Result<bool, RenderError> {
        let events = cap::parse(capture).map_err(RenderError::Cap)?;
        for event in &events {
            match event {
                CapEvent::Open(_) => {}
                CapEvent::Call(call) => self.exec_call(call)?,
                CapEvent::Memory(mem) => self.exec_memory(mem)?,
                CapEvent::Trap(trap) => self.exec_trap(trap)?,
            }
        }
        Ok(self.rendered)
    }

    fn exec_call(&mut self, call: &CapCall) -> Result<(), RenderError> {
        let mut struct_in = call.struct_in.clone();
        // macOS 27 QUEUE_CREATE tail adaptation: the legacy
        // (0xffffffff, 1) pair at 0x408/0x40c becomes (1, 0). Idempotent —
        // a fresh macOS 27 capture already carries (1, 0).
        if call.selector == SEL_QUEUE_CREATE && struct_in.len() >= 0x410 {
            let w408 = u32::from_le_bytes(struct_in[0x408..0x40c].try_into().unwrap());
            let w40c = u32::from_le_bytes(struct_in[0x40c..0x410].try_into().unwrap());
            if w408 == 0xffff_ffff && w40c == 1 {
                struct_in[0x408..0x40c].copy_from_slice(&1u32.to_le_bytes());
                struct_in[0x40c..0x410].copy_from_slice(&0u32.to_le_bytes());
            }
        }
        self.addr_map.patch_u64_buf(&mut struct_in);

        let out_cap = call.struct_out_sz.max(64) as usize;
        let mut sout = vec![0u8; out_cap];
        let mut out_sz = call.struct_out_sz as usize;
        let rc = unsafe {
            ffi::IOConnectCallMethod(
                self.conn,
                call.selector,
                if call.scal_in.is_empty() {
                    std::ptr::null()
                } else {
                    call.scal_in.as_ptr()
                },
                call.scal_in.len() as u32,
                if struct_in.is_empty() {
                    std::ptr::null()
                } else {
                    struct_in.as_ptr().cast::<c_void>()
                },
                struct_in.len(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                if out_sz > 0 {
                    sout.as_mut_ptr().cast::<c_void>()
                } else {
                    std::ptr::null_mut()
                },
                if out_sz > 0 {
                    &mut out_sz
                } else {
                    std::ptr::null_mut()
                },
            )
        };
        if rc != call.rc {
            return Err(RenderError::Iokit("selector call", rc));
        }
        if rc == 0 {
            let live = &sout[..out_sz.min(sout.len())];
            match call.selector {
                SEL_NEW_RESOURCE => {
                    self.addr_map.learn_resource_maps(&call.cap_struct, live);
                }
                SEL_SHMEM => {
                    self.addr_map.learn_shmem_maps(&call.cap_struct, live, None);
                }
                SEL_NOTIF_QUEUE => {
                    self.addr_map
                        .learn_shmem_maps(&call.cap_struct, live, Some(0x4000));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn exec_memory(&mut self, mem: &CapMemory) -> Result<(), RenderError> {
        match mem.kind {
            CAP_MEMORY_RESOURCE => {
                if !self.addr_map.contains(mem.address) {
                    return Err(RenderError::Unmapped(mem.address));
                }
                let target = self.addr_map.remap(mem.address);
                let mut buf = mem.data.clone();
                self.addr_map.patch_u64_buf(&mut buf);
                // SAFETY: `target` is the live CPU mapping of the resource
                // the kext just allocated; `buf.len()` is the captured
                // region size, which fits the mapping.
                unsafe {
                    std::ptr::copy_nonoverlapping(buf.as_ptr(), target as *mut u8, buf.len());
                }
                Ok(())
            }
            CAP_MEMORY_TRAP_AUX => {
                let ptr = self.alloc_aligned(mem.data.len() + 0x10)?;
                self.addr_map
                    .add_range(mem.address, ptr as u64, mem.data.len() as u64);
                let mut buf = mem.data.clone();
                self.addr_map.patch_u64_buf(&mut buf);
                // SAFETY: `ptr` is a fresh 16-aligned block of
                // `mem.data.len() + 0x10` bytes; `buf.len()` <= that.
                unsafe {
                    std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr as *mut u8, buf.len());
                }
                Ok(())
            }
            CAP_MEMORY_EXPECTED => {
                if !self.addr_map.contains(mem.address) {
                    return Err(RenderError::Unmapped(mem.address));
                }
                let target = self.addr_map.remap(mem.address);
                let deadline = Instant::now() + EXPECTED_TIMEOUT;
                loop {
                    // SAFETY: `target` is the live mapping of the captured
                    // expected-output word; `mem.data.len()` bytes are
                    // CPU-readable there.
                    let actual =
                        unsafe { std::slice::from_raw_parts(target as *const u8, mem.data.len()) };
                    if actual == mem.data.as_slice() {
                        self.rendered = true;
                        self.observed = actual.to_vec();
                        return Ok(());
                    }
                    if Instant::now() >= deadline {
                        return Err(RenderError::Timeout);
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
            }
            other => Err(RenderError::Iokit("memory kind", other as i32)),
        }
    }

    fn exec_trap(&mut self, trap: &CapTrap) -> Result<(), RenderError> {
        // p4 points at the descriptor block inside the snap allocation,
        // `p4_offset` bytes past the snap base (the capture's p4 - p3).
        let p4_offset = trap.p4.wrapping_sub(trap.p3) as usize;
        let alloc_sz = trap.snap.len() + SNAP_SLACK;
        let base_ptr = self.alloc_aligned(alloc_sz)?;
        let base = base_ptr as u64;

        // Copy the snap, remap its callback pointers (the trap-aux
        // descriptor blocks) to the live blocks, then re-copy.
        let mut snap = trap.snap.clone();
        self.addr_map.patch_u64_buf(&mut snap);
        // SAFETY: `base_ptr` is a fresh 16-aligned block of `alloc_sz`
        // bytes; `snap.len()` (<= the original snap length) fits.
        unsafe {
            std::ptr::copy_nonoverlapping(snap.as_ptr(), base_ptr as *mut u8, snap.len());
        }

        let p4 = if p4_offset > 0 && p4_offset < alloc_sz {
            base + p4_offset as u64
        } else {
            0
        };
        let kr = unsafe {
            crate::native::sys::IOConnectTrap4(
                self.conn,
                trap.trap_idx,
                trap.p1 as usize,
                trap.p2 as usize,
                base as usize,
                p4 as usize,
            )
        };
        if kr != trap.expected_rc {
            return Err(RenderError::Trap(kr));
        }
        Ok(())
    }

    fn alloc_aligned(&mut self, size: usize) -> Result<*mut c_void, RenderError> {
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { crate::native::sys::posix_memalign(&mut ptr, 16, size) };
        if rc != 0 || ptr.is_null() {
            return Err(RenderError::Alloc);
        }
        self.allocations.push(ptr);
        Ok(ptr)
    }
}

impl Drop for RenderSession {
    fn drop(&mut self) {
        for &ptr in &self.allocations {
            unsafe { crate::native::sys::free(ptr) };
        }
        if self.conn != 0 {
            unsafe { ffi::IOServiceClose(self.conn) };
        }
        if self.service != 0 {
            unsafe { ffi::IOObjectRelease(self.service) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The G18G triangle capture lives in the repo's reference corpus.
    fn triangle_capture() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        );
        std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    #[test]
    fn parse_g18g_triangle_capture() {
        let events = cap::parse(&triangle_capture()).expect("parse");
        let calls = events
            .iter()
            .filter(|e| matches!(e, CapEvent::Call(_)))
            .count();
        let mems = events
            .iter()
            .filter(|e| matches!(e, CapEvent::Memory(_)))
            .count();
        let traps = events
            .iter()
            .filter(|e| matches!(e, CapEvent::Trap(_)))
            .count();
        // The pinned G18G triangle shape: 44 setup calls, 26 resources +
        // 2 trap-aux + 1 expected, 1 TRAP0.
        assert_eq!(calls, 44, "setup call count");
        assert_eq!(mems, 29, "memory region count");
        assert_eq!(traps, 1, "trap count");
    }

    /// The M1 proof: dxdirect's own native path renders the triangle.
    /// Ignored by default (submits GPU work); run on the M6 host:
    ///   cargo test -p dxd-agx --lib render_session -- --ignored --nocapture
    #[test]
    #[ignore = "submits GPU render work on the M6 host"]
    fn dxdirect_renders_the_g18g_triangle() {
        let capture = triangle_capture();
        let mut session = RenderSession::open().expect("open AGX");
        let rendered = session.replay(&capture).expect("replay");
        assert!(rendered, "triangle rendered");
        // BGRA red center pixel: 00 00 ff ff.
        assert_eq!(session.observed, vec![0x00, 0x00, 0xff, 0xff]);
    }
}
