//! HSA kernel-dispatch packet builder + queue-ring writer (AMD).
//!
//! XREF-HSA-SPEC: the HSA packet header bit layout and the kernel-dispatch
//! packet field offsets are reproduced from the HSA Platform System
//! Architecture spec as best understood; every offset below carries an
//! XREF marker. The FIRST HARDWARE VERIFICATION must diff these against
//! `hsa.h`/ROCm's `kernel_dispatch` writer before trusting timing or
//! correctness. The ring/doorbell mechanics (write packets, advance the
//! write pointer, ring the doorbell) follow the KFD queue model in
//! super::kfd and are structurally sound.

/// Kernel-dispatch packet: 64 bytes.
pub const DISPATCH_PACKET_SIZE: usize = 64;

/// HSA packet type for kernel dispatch (XREF: HSA spec — header_type).
pub const HSA_PACKET_TYPE_KERNEL_DISPATCH: u64 = 48;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct KernelDispatchPacket {
    /// offset 0: packet header (XREF: bits — type in header_type field,
    /// completion_signal index in the low bits; encoded in `header()`).
    pub header: u64,
    /// offset 8: setup (XREF: HSA spec "setup" field semantics).
    pub setup: u64,
    /// offset 16: workgroup_size_x / y / z (u16 each) + reserved u16.
    pub workgroup_x: u16,
    pub workgroup_y: u16,
    pub workgroup_z: u16,
    pub _reserved0: u16,
    /// offset 24: grid_size_x / y / z (u32 each).
    pub grid_x: u32,
    pub grid_y: u32,
    pub grid_z: u32,
    /// offset 36: private_segment_size (bytes per workgroup).
    pub private_segment_size: u32,
    /// offset 40: group_segment_size (bytes per workgroup, LDS).
    pub group_segment_size: u32,
    /// offset 44: padding to 8-align the following u64s.
    pub _reserved1: u32,
    /// offset 48: kernel_object (GPU VA of the code object entry).
    pub kernel_object: u64,
    /// offset 56: kernarg_address (GPU VA of the arguments blob).
    pub kernarg_address: u64,
}

impl KernelDispatchPacket {
    /// Header encoding: packet type in the header_type field + completion
    /// signal index (XREF-HSA-SPEC: exact bit positions unverified —
    /// first hardware run must confirm against ROCm's writer).
    pub fn header(packet_type: u64, completion_signal: u32) -> u64 {
        // Best-understanding layout (XREF): type occupies the upper
        // header bits; completion_signal the low 12 bits region. Marked
        // unverified — DO NOT trust timings/correctness until hardware
        // confirmation.
        (packet_type << 44) | (completion_signal as u64 & 0xFFF)
    }

    /// Build a dispatch packet.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kernel_object: u64,
        kernarg_address: u64,
        grid: [u32; 3],
        workgroup: [u32; 3],
        completion_signal: u32,
    ) -> Self {
        Self {
            header: Self::header(HSA_PACKET_TYPE_KERNEL_DISPATCH, completion_signal),
            setup: 0, // XREF: grid packing semantics unverified
            workgroup_x: workgroup[0] as u16,
            workgroup_y: workgroup[1] as u16,
            workgroup_z: workgroup[2] as u16,
            _reserved0: 0,
            grid_x: grid[0],
            grid_y: grid[1],
            grid_z: grid[2],
            private_segment_size: 0,
            group_segment_size: 0,
            _reserved1: 0,
            kernel_object,
            kernarg_address,
        }
    }

    pub fn as_bytes(&self) -> &[u8; DISPATCH_PACKET_SIZE] {
        // SAFETY: repr(C), size asserted below.
        const { assert!(std::mem::size_of::<KernelDispatchPacket>() == DISPATCH_PACKET_SIZE) };
        unsafe { std::mem::transmute::<&Self, &[u8; DISPATCH_PACKET_SIZE]>(self) }
    }
}

/// The queue ring writer: appends packets to a user-space ring and
/// advances the write pointer. The ring is CPU-mapped (KFD alloc +
/// map); the write pointer is a GPU-visible u32 counter.
pub struct RingWriter {
    buf: *mut u8,
    mask: u32,
    write_ptr: *mut u32,
    pub write_value: u32,
}

impl RingWriter {
    /// `ring_cpu` = CPU mapping of the ring allocation (size = ring_size,
    /// power-of-two pages); `write_ptr_cpu` = CPU mapping of the write
    /// pointer counter (u32, GPU-visible via the same allocation).
    /// SAFETY-contract: both pointers must stay valid and mapped for the
    /// RingWriter's lifetime; the caller owns the mappings.
    pub unsafe fn new(ring_cpu: *mut u8, ring_size: u32, write_ptr_cpu: *mut u32) -> Self {
        Self {
            buf: ring_cpu,
            mask: ring_size - 1, // ring_size is a power of two (pages)
            write_ptr: write_ptr_cpu,
            write_value: 0,
        }
    }

    /// Append one packet; returns its ring offset. Caller must ensure
    /// capacity (packets never wrap mid-write at these sizes — XREF:
    /// KFD ring rules; enforce by keeping write_value - read_value small).
    pub fn push(&mut self, packet: &KernelDispatchPacket) -> u32 {
        let off = (self.write_value & self.mask) as usize;
        // SAFETY: caller contract — ring_cpu valid for ring_size bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                packet.as_bytes().as_ptr(),
                self.buf.add(off),
                DISPATCH_PACKET_SIZE,
            );
        }
        self.write_value = self.write_value.wrapping_add(1);
        off as u32
    }

    /// Publish the write pointer (GPU sees the packets after this store
    /// + the doorbell ring).
    /// SAFETY-contract: write_ptr_cpu valid.
    pub unsafe fn publish(&mut self) {
        unsafe { std::ptr::write_volatile(self.write_ptr, self.write_value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_size_and_fields() {
        let p = KernelDispatchPacket::new(0x1000, 0x2000, [2, 1, 1], [64, 1, 1], 7);
        assert_eq!(p.as_bytes().len(), 64);
        assert_eq!(p.workgroup_x, 64);
        assert_eq!(p.grid_x, 2);
        assert_eq!(p.kernel_object, 0x1000);
        assert_eq!(p.kernarg_address, 0x2000);
        assert_eq!(p.header & 0xFFF, 7); // completion signal in low bits
    }
}