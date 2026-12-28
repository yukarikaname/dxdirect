//! NVIDIA vendor knowledge encoded from the M1L work (RTX 5060 test host /
//! GB206, driver 620.85.02, December 2026).
//!
//! M1L proved the full direct path on real hardware: DXIL -> SPIR-V ->
//! NIR -> NAK -> RM/UVM command submission, bit-exact GPU readback
//! (three reproductions, including post-reboot). This module encodes
//! everything learned so a dxdirect-native NVIDIA backend (or any port)
//! starts from proven facts, not rediscovery.
//!
//! Source of truth for the runtime mechanics: the M1L-lifted tree on
//! the test host (~/dxdirect-ref/native-dx12-linux, commits 845ab9f -> 594d0ba
//! -> c0c7ed0) and backends/agx/NOTES-macos27-G18.md in this repo.

/// GB206 (RTX 5060) PCI identity.
pub const GB206_PCI_DEVICE_ID: u16 = 0x2d05;
pub const NVIDIA_PCI_VENDOR_ID: u16 = 0x10de;

/// Compute class for GB206: **BLACKWELL_COMPUTE_B = 0xCEC0**.
/// M1L discovery: g_gpu_class_list.c shows GB206 uses class B; both
/// ADA_COMPUTE_A (0xC9C0, the upstream RTX-4090 pin) and
/// BLACKWELL_COMPUTE_A (0xCDC0) were rejected by the driver with
/// NV_ERR_NOT_SUPPORTED. (XREF: other Blackwell chips may differ —
/// check g_gpu_class_list.c per chip.)
pub const GB206_COMPUTE_CLASS: u32 = 0xCEC0;

/// Shader shared-memory window MUST be 4 GiB-aligned on Hopper+.
/// M1L discovery: Ada's 0xfe000000 window triggered Xid 69 at
/// SET_SHADER_SHARED_MEMORY_WINDOW_B; NVK uses 1<<32 alignment.
pub const SMEM_WINDOW_ALIGN_MASK: u64 = (1 << 32) - 1;

/// Memory type: NV01_MEMORY_SYSTEM is required for the M1L path;
/// LOCAL_USER was rejected with INVALID_ARGUMENT (0x1F).
pub const MEM_SYSTEM_REQUIRED: bool = true;

/// Blackwell QMD = 384 bytes (Qmd5_0) vs Ada's 256.
/// M1L discovery: the upstream fixed 256 B buffer would have silently
/// failed; the adaptive buffer caught it (nak_qmd_size_B via Qmd5_0).
pub const QMD_SIZE_BLACKWELL: usize = 384;
pub const QMD_SIZE_ADA: usize = 256;

/// Driver ABI drift 615 -> 620 (M1L measurement; abi.json regenerated
/// from 620.85.02 headers): exactly 2 structs changed, 0 constants:
///   NV_CHANNEL_GROUP_ALLOCATION_PARAMETERS: 28 -> 32 B (new
///   hObjectError @ 0)
///   NV_CTXSHARE_ALLOCATION_PARAMETERS: 12 -> 16 B
/// Both sit on the channel-allocation path — runtime blob builders must
/// track the driver version.
pub const ABI_DRIFT_615_620: &[(&str, u32, u32)] = &[
    ("NV_CHANNEL_GROUP_ALLOCATION_PARAMETERS", 28, 32),
    ("NV_CTXSHARE_ALLOCATION_PARAMETERS", 12, 16),
];

/// GET_CTX_BUFFER_INFO is denied (0x1B) on this path — M1L used the
/// REPORTED_TOTAL_SIZE region profile instead.
pub const GET_CTX_BUFFER_INFO_DENIED: i32 = 0x1B;

/// Workload completion protocol observed in the NDX12-style runtime:
/// the kernel writes a 32-bit sentinel ("signal") to a known arena
/// offset on completion (M1L's affine-u32: offset 3072, value
/// 0xc0ffee01 — the sentinel value is workload-defined, the mechanism
/// is not). CPU-side concurrent polling of that slot is CONTAMINATING
/// (documented: 14 ms ±0.1% observer-effect artifact on UVM mappings)
/// — completion observation must go through the runtime's own reader
/// path (ring counters via NativeWords) or GPU-side timestamps.
pub mod completion_protocol {
    /// M1L affine-u32 signal slot (arena byte offset) — workload-specific.
    pub const M1L_AFFINE_SIGNAL_OFFSET: u64 = 3072;
    /// M1L affine-u32 signal sentinel value — workload-specific.
    pub const M1L_AFFINE_SIGNAL_VALUE: u32 = 0xc0ffee01;
}

/// The proven execution seam: the M1L-lifted NDX12 runtime on the test host
/// (~/ndx12-m1l; tree at ~/dxdirect-ref/native-dx12-linux).
/// A dxdirect-native NVIDIA backend replaces this with direct RM ioctls
/// using the constants above; until then, execution bridges to the
/// runtime (one-shot factory, bit-exact proven 3x).
pub const PROVEN_RUNTIME: &str = "ndx12-m1l (RTX 5060 test host) — bit-exact affine-u32 readback x3";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_m1l_record() {
        assert_eq!(GB206_COMPUTE_CLASS, 0xCEC0);
        assert_eq!(QMD_SIZE_BLACKWELL, 384);
        assert_eq!(completion_protocol::M1L_AFFINE_SIGNAL_VALUE, 0xc0ffee01);
        assert_eq!(ABI_DRIFT_615_620.len(), 2);
    }
}