//! NVIDIA pushbuffer / GPFIFO publication primitives.
//!
//! This module encodes the CPU-side half of the proven M1L submission
//! spine (RTX 5060 / GB206, driver 620.85.02):
//!
//!   * DMA_INCR packet framing — every method is an 8-byte pair
//!     `(header, value)`; the header packs `OPCODE(0x1) << 29 |
//!     COUNT << 16 | SUBCHANNEL << 13 | METHOD >> 2`. Host methods
//!     (`NVC56F_*`) run on subchannel 0, compute methods (`NVC9C0_*`)
//!     on subchannel 1.
//!   * the host-only semaphore-release pushbuffer: MEMBAR barrier,
//!     L2->sysmem invalidate, then a 32-bit semaphore `RELEASE` with
//!     WFI. This is the F1k submission smoke workload — it exercises
//!     ring entry + GPPut + doorbell + pushbuffer fetch + method
//!     execution + completion without touching any shader engine.
//!   * the GPFIFO ring entry encoding (`NVC56F_GP_ENTRY0/1_*`): the low
//!     word carries address bits 2..31 at shift 2, the high word carries
//!     address bits 32..39 at shift 0 and `byte_length / 4` at shift 10.
//!
//! Publication discipline (proven order): pushbuffer bytes and the ring
//! entry are in memory first, then `GPPut` (USERD + 0x8c, entry units —
//! the reference writes `1` for a one-entry flight), then a fence, then
//! the doorbell (USERMODE + `NVC361_NOTIFY_CHANNEL_PENDING`) with the
//! work submit token. GSP-RM updates `GPGet` lazily, so completion is
//! observed through the semaphore slot, never through `GPGet`.
//!
//! All constants are pinned to the driver 620.85.02 field tables by the
//! tests at the bottom of this file.

/// DMA_INCR header fields (NVC56F_DMA_INCR_*).
pub const DMA_INCR_OPCODE: u32 = 0x1; // [31:29], value 0x1
pub const DMA_INCR_COUNT_SHIFT: u32 = 16; // [28:16]
pub const DMA_INCR_SUBCHANNEL_SHIFT: u32 = 13; // [15:13]
// The ADDRESS field [11:0] sits at shift 0 and carries `method / 4`.

/// Subchannels: host (`NVC56F_*`) methods on 0, compute (`NVC9C0_*`) on 1.
pub const SUBCHANNEL_HOST: u32 = 0;
pub const SUBCHANNEL_COMPUTE: u32 = 1;

/// Host method addresses (NVC56F_*).
pub const NVC56F_MEM_OP_A: u32 = 0x28;
pub const NVC56F_MEM_OP_B: u32 = 0x2c;
pub const NVC56F_MEM_OP_C: u32 = 0x30;
pub const NVC56F_MEM_OP_D: u32 = 0x34;
pub const NVC56F_SEM_ADDR_LO: u32 = 0x5c;
pub const NVC56F_SEM_ADDR_HI: u32 = 0x60;
pub const NVC56F_SEM_PAYLOAD_LO: u32 = 0x64;
pub const NVC56F_SEM_PAYLOAD_HI: u32 = 0x68;
pub const NVC56F_SEM_EXECUTE: u32 = 0x6c;

/// `NVC56F_MEM_OP_C_MEMBAR_TYPE` [2:0].
pub const MEM_OP_C_MEMBAR_TYPE_SHIFT: u32 = 0;
pub const MEM_OP_C_MEMBAR_TYPE_SYS_MEMBAR: u32 = 0x0;

/// `NVC56F_MEM_OP_D_OPERATION` [31:27].
pub const MEM_OP_D_OPERATION_SHIFT: u32 = 27;
pub const MEM_OP_D_OPERATION_MEMBAR: u32 = 0x5;
pub const MEM_OP_D_OPERATION_L2_SYSMEM_INVALIDATE: u32 = 0xe;

/// `NVC56F_SEM_ADDR_LO_OFFSET` [31:2]: the semaphore GPU VA >> 2.
pub const SEM_ADDR_LO_OFFSET_SHIFT: u32 = 2;
/// `NVC56F_SEM_ADDR_HI_OFFSET` [7:0]: semaphore GPU VA bits 32..39.
pub const SEM_ADDR_HI_OFFSET_SHIFT: u32 = 0;

/// `NVC56F_SEM_EXECUTE` fields.
pub const SEM_EXECUTE_OPERATION_SHIFT: u32 = 0; // [2:0]
pub const SEM_EXECUTE_OPERATION_RELEASE: u32 = 0x1;
pub const SEM_EXECUTE_RELEASE_WFI_SHIFT: u32 = 20; // [20:20]
pub const SEM_EXECUTE_RELEASE_WFI_EN: u32 = 0x1;
pub const SEM_EXECUTE_PAYLOAD_SIZE_SHIFT: u32 = 24; // [24:24]
pub const SEM_EXECUTE_PAYLOAD_SIZE_32BIT: u32 = 0x0;
pub const SEM_EXECUTE_RELEASE_TIMESTAMP_SHIFT: u32 = 25; // [25:25]
pub const SEM_EXECUTE_RELEASE_TIMESTAMP_DIS: u32 = 0x0;

/// GPFIFO ring entry fields (NVC56F_GP_ENTRY0/1_*).
pub const GP_ENTRY0_GET_SHIFT: u32 = 2; // [31:2] <- address bits 2..31
pub const GP_ENTRY0_GET_MASK: u32 = 0x3fff_ffff;
pub const GP_ENTRY1_GET_HI_SHIFT: u32 = 0; // [7:0] <- address bits 32..39
pub const GP_ENTRY1_GET_HI_MASK: u32 = 0xff;
pub const GP_ENTRY1_LENGTH_SHIFT: u32 = 10; // [30:10] <- byte_length / 4
pub const GP_ENTRY1_LENGTH_MASK: u32 = 0x1f_ffff;

/// The host-only semaphore-release pushbuffer: 13 method/value pairs.
pub const SEMAPHORE_RELEASE_PAIRS: usize = 13;
/// Its size in bytes.
pub const SEMAPHORE_RELEASE_BYTES: usize = 8 * SEMAPHORE_RELEASE_PAIRS;

/// Encode one DMA_INCR header for `method` on `subchannel` with count 1.
pub fn dma_incr_header(method: u32, subchannel: u32) -> u32 {
    debug_assert!(method % 4 == 0 && method / 4 <= 0xfff);
    debug_assert!(subchannel <= 7);
    (DMA_INCR_OPCODE << 29)
        | (1 << DMA_INCR_COUNT_SHIFT)
        | (subchannel << DMA_INCR_SUBCHANNEL_SHIFT)
        | (method / 4)
}

/// One method/value pair as 8 little-endian bytes.
pub fn dma_incr(method: u32, subchannel: u32, value: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&dma_incr_header(method, subchannel).to_le_bytes());
    out[4..8].copy_from_slice(&value.to_le_bytes());
    out
}

/// Build the host-only semaphore-release pushbuffer for the 32-bit
/// semaphore at `completion_gpu_va` signalling `signal`.
///
/// Sequence (the proven host tail of the M1L control image): MEMBAR
/// barrier, L2->sysmem invalidate, then `SEM_ADDR_LO/HI`, payload and
/// `SEM_EXECUTE { RELEASE | WFI | 32-bit | no timestamp }`.
pub fn semaphore_release_pushbuffer(
    completion_gpu_va: u64,
    signal: u32,
) -> [u8; SEMAPHORE_RELEASE_BYTES] {
    let mut out = [0u8; SEMAPHORE_RELEASE_BYTES];
    let mut pairs = [
        (NVC56F_MEM_OP_A, 0u32),
        (NVC56F_MEM_OP_B, 0),
        (
            NVC56F_MEM_OP_C,
            MEM_OP_C_MEMBAR_TYPE_SYS_MEMBAR << MEM_OP_C_MEMBAR_TYPE_SHIFT,
        ),
        (
            NVC56F_MEM_OP_D,
            MEM_OP_D_OPERATION_MEMBAR << MEM_OP_D_OPERATION_SHIFT,
        ),
        (NVC56F_MEM_OP_A, 0),
        (NVC56F_MEM_OP_B, 0),
        (
            NVC56F_MEM_OP_C,
            MEM_OP_C_MEMBAR_TYPE_SYS_MEMBAR << MEM_OP_C_MEMBAR_TYPE_SHIFT,
        ),
        (
            NVC56F_MEM_OP_D,
            MEM_OP_D_OPERATION_L2_SYSMEM_INVALIDATE << MEM_OP_D_OPERATION_SHIFT,
        ),
        (
            NVC56F_SEM_ADDR_LO,
            (((completion_gpu_va as u32) & 0xffff_ffff) >> 2) << SEM_ADDR_LO_OFFSET_SHIFT,
        ),
        (
            NVC56F_SEM_ADDR_HI,
            ((completion_gpu_va >> 32) as u32 & 0xff) << SEM_ADDR_HI_OFFSET_SHIFT,
        ),
        (NVC56F_SEM_PAYLOAD_LO, signal),
        (NVC56F_SEM_PAYLOAD_HI, 0),
        (
            NVC56F_SEM_EXECUTE,
            (SEM_EXECUTE_OPERATION_RELEASE << SEM_EXECUTE_OPERATION_SHIFT)
                | (SEM_EXECUTE_RELEASE_WFI_EN << SEM_EXECUTE_RELEASE_WFI_SHIFT)
                | (SEM_EXECUTE_PAYLOAD_SIZE_32BIT << SEM_EXECUTE_PAYLOAD_SIZE_SHIFT)
                | (SEM_EXECUTE_RELEASE_TIMESTAMP_DIS << SEM_EXECUTE_RELEASE_TIMESTAMP_SHIFT),
        ),
    ];
    let mut offset = 0;
    for (method, value) in pairs {
        let pair = dma_incr(method, SUBCHANNEL_HOST, value);
        out[offset..offset + 8].copy_from_slice(&pair);
        offset += 8;
    }
    out
}

/// Encode the GPFIFO ring entry for a pushbuffer at GPU VA `address` with
/// `byte_length` bytes. Mirrors the proven `gp_entry` profile: address
/// bits 2..31 in the low word at shift 2, bits 32..39 plus
/// `byte_length / 4` in the high word.
pub fn gpfifo_entry(address: u64, byte_length: u64) -> Option<[u8; 8]> {
    if address == 0 || address >= (1 << 40) || address % 4 != 0 {
        return None;
    }
    if byte_length == 0
        || byte_length % 4 != 0
        || byte_length > (GP_ENTRY1_LENGTH_MASK as u64 + 1) * 4
    {
        return None;
    }
    // The reference profile shifts first, then masks: address bits 2..31
    // land in the low word at shift 2 (bits 30/31 of the address survive).
    let low =
        (((address >> GP_ENTRY0_GET_SHIFT) as u32) & GP_ENTRY0_GET_MASK) << GP_ENTRY0_GET_SHIFT;
    let high = ((address >> 32) as u32 & GP_ENTRY1_GET_HI_MASK) << GP_ENTRY1_GET_HI_SHIFT
        | (((byte_length / 4) & GP_ENTRY1_LENGTH_MASK as u64) as u32) << GP_ENTRY1_LENGTH_SHIFT;
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&low.to_le_bytes());
    out[4..8].copy_from_slice(&high.to_le_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dma_incr_header_matches_driver_framing() {
        // OPCODE 1 << 29 | COUNT 1 << 16 | subchannel << 13 | method >> 2.
        assert_eq!(
            dma_incr_header(NVC56F_SEM_EXECUTE, SUBCHANNEL_HOST),
            0x2001_001b
        );
        assert_eq!(
            dma_incr_header(NVC56F_MEM_OP_A, SUBCHANNEL_HOST),
            0x2001_000a
        );
        // A compute method would sit on subchannel 1.
        assert_eq!(
            dma_incr_header(0x100, SUBCHANNEL_COMPUTE) & (7 << 13),
            1 << 13
        );
    }

    #[test]
    fn semaphore_release_sequence_is_pinned() {
        // Completion at GPU VA 0x2000_0c00, signal 0xc0ffee01.
        let raw = semaphore_release_pushbuffer(0x2000_0c00, 0xc0ff_ee01);
        assert_eq!(raw.len(), 104);
        // Pair 0..3: MEMBAR barrier (A=0, B=0, C=SYS_MEMBAR, D=MEMBAR).
        assert_eq!(&raw[0..8], &dma_incr(NVC56F_MEM_OP_A, SUBCHANNEL_HOST, 0));
        assert_eq!(&raw[16..24], &dma_incr(NVC56F_MEM_OP_C, SUBCHANNEL_HOST, 0));
        assert_eq!(
            &raw[24..32],
            &dma_incr(NVC56F_MEM_OP_D, SUBCHANNEL_HOST, 0x5 << 27)
        );
        // Pair 4..7: L2->sysmem invalidate.
        assert_eq!(
            &raw[56..64],
            &dma_incr(NVC56F_MEM_OP_D, SUBCHANNEL_HOST, 0xe << 27)
        );
        // Pair 8: SEM_ADDR_LO = (va >> 2) at [31:2].
        assert_eq!(
            &raw[64..72],
            &dma_incr(
                NVC56F_SEM_ADDR_LO,
                SUBCHANNEL_HOST,
                (0x2000_0c00u32 >> 2) << 2
            )
        );
        // Pair 9: SEM_ADDR_HI = va >> 32 at [7:0] (zero for a low VA).
        assert_eq!(
            &raw[72..80],
            &dma_incr(NVC56F_SEM_ADDR_HI, SUBCHANNEL_HOST, 0x00 << 0)
        );
        // Pair 10/11: payload.
        assert_eq!(
            &raw[80..88],
            &dma_incr(NVC56F_SEM_PAYLOAD_LO, SUBCHANNEL_HOST, 0xc0ff_ee01)
        );
        assert_eq!(
            &raw[88..96],
            &dma_incr(NVC56F_SEM_PAYLOAD_HI, SUBCHANNEL_HOST, 0)
        );
        // Pair 12: SEM_EXECUTE = RELEASE | WFI | 32-bit | no timestamp.
        assert_eq!(
            &raw[96..104],
            &dma_incr(NVC56F_SEM_EXECUTE, SUBCHANNEL_HOST, 0x1 | (0x1 << 20))
        );
        // High VA bits land in the SEM_ADDR_HI value word (pair 9).
        let raw = semaphore_release_pushbuffer(0x1_0020_0000, 1);
        assert_eq!(raw[76..80], 0x01u32.to_le_bytes());
    }

    #[test]
    fn gpfifo_entry_matches_proven_encoding() {
        // Address 0x2000_0800, 104 bytes: bits 2..31 of the address
        // survive in the low word (bit 30 included).
        let entry = gpfifo_entry(0x2000_0800, 104).unwrap();
        let low = u32::from_le_bytes(entry[0..4].try_into().unwrap());
        let high = u32::from_le_bytes(entry[4..8].try_into().unwrap());
        assert_eq!(low, 0x2000_0800);
        assert_eq!(high, (0 << 0) | ((104 / 4) << 10));
        // Address bits 32..39 land in the high word.
        let entry = gpfifo_entry(0x1_0000_0400, 8).unwrap();
        let high = u32::from_le_bytes(entry[4..8].try_into().unwrap());
        assert_eq!(high, (1 << 0) | ((8 / 4) << 10));
        // Rejections.
        assert!(gpfifo_entry(0, 8).is_none());
        assert!(gpfifo_entry(0x2000_0801, 8).is_none(), "must be 4-aligned");
        assert!(gpfifo_entry(0x2000_0800, 0).is_none());
        assert!(
            gpfifo_entry(0x2000_0800, 6).is_none(),
            "length must be 4-aligned"
        );
        assert!(gpfifo_entry(1 << 40, 8).is_none(), "address below 2^40");
    }
}
