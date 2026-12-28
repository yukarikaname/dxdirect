// Adapted from asahi Linux `drivers/gpu/drm/asahi/m5/render_desc.rs`
// (aurora-silicon/linux @ e50ba38b24140fc0751b811ea093c8f843bcec76),
// SPDX-License-Identifier: GPL-2.0-only OR MIT — used under the MIT option.
// See THIRD_PARTY.md.

//! G17/G18 render descriptor encoder (common resource lowering).
//!
//! `G17pRenderParameters` is the firmware-level render-pass parameter
//! vector; the TA (tiler) and fragment (3D) register programs and the
//! 0x9c0 / 0x2240-byte firmware descriptors are derived from it. The
//! register lists match the kext exactly (same writes, same unique
//! registers, same order — verified against 2048-byte captures of the
//! native TA and 3D command records on the reference chip):
//!
//!   TA  73 writes, 71 unique, list ends at +0x3cc
//!   3D  89 writes, 86 unique, list ends at +0x4cc
//!
//! Address encoding rules (oracle-verified against captured TA command
//! records): tilemap/TPC/heapmeta/layermeta are ALWAYS context-relative
//! offsets (never full VAs on this generation); deflake/scissor/etc. are
//! compact user-window offsets relative to `G17P_USER_BASE` (2^36); the
//! VDM control stream (`encoder`) is a GART-window offset relative to the
//! same base unless `absolute_pointers` is set.

pub const TA_REGISTER_COUNT: usize = 73;
pub const FRAGMENT_REGISTER_COUNT: usize = 89;
pub const PARTIAL_STORE_REGISTER_COUNT: usize = 16;
pub const PARTIAL_RESUME_REGISTER_COUNT: usize = 23;
pub const PARTIAL_LOAD_REGISTER_COUNT: usize = 10;
/// A register write: u32 number + u64 value, 12 bytes on the wire.
pub const REGISTER_BYTES: usize = 12;

pub const TA_DESCRIPTOR_SIZE: usize = 0x9c0;
pub const FRAGMENT_DESCRIPTOR_SIZE: usize = 0x2240;

/// Assert the counts so a future truncated capture cannot produce a
/// wrong conclusion again.
const _: () = assert!(TA_REGISTER_COUNT == 73);
const _: () = assert!(FRAGMENT_REGISTER_COUNT == 89);

/// Native render-setup field copied through command descriptor +0xc00 to
/// the final 3D command tail at +0x2110 (invariant all-ones value).
const G17P_FRAGMENT_TAIL_SETUP_WORD: u32 = u32::MAX;

/// J700 shared-runtime flag snapshot copied by native 3D submit into
/// type-1 command lanes +0x2124/+0x2128 (working snapshot: 1/1).
const G17P_NEO_FRAGMENT_SHARED_RUNTIME_FLAG_SNAPSHOT: [u32; 2] = [1, 1];

/// Resource specifiers of the reference program set.
pub const G17P_EOT_RESOURCE_SPEC: u64 = 0x8;
pub const G17P_LOAD_RESOURCE_SPEC: u64 = 0x0007_8000_0000_0040;
pub const G17P_SOURCE_BG_PIPELINE: u64 = 0x0000_0100_0199_0240;
pub const G17P_SOURCE_EOT_PIPELINE: u64 = 0x0000_0100_0199_0640;

const TILE_WIDTH: u64 = 32;
const TILE_HEIGHT: u64 = 32;
const MACRO_TILES_X: u64 = 4;
const MACRO_TILES_Y: u64 = 4;
const REGION_ENTRY_SIZE: u64 = 5;

/// Base of the architectural user/GART window (2^36). Lower-root user
/// addresses are encoded relative to this base.
pub const G17P_USER_BASE: u64 = 0x10_0000_0000;
/// VDM user-window size (2^39): bit 39 selects the upper UAT root.
pub const G17P_VDM_USER_WINDOW_SIZE: u64 = 1 << 39;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RenderBuildError {
    ZeroDimensions,
    LayerCountOutOfRange,
    UtileDimensions,
    AddressBeforeContext,
    UserAddressOutOfRange,
    VdmAddressOutOfRange,
    BufferTooSmall,
    ArithmeticOverflow,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct RegisterWrite {
    pub number: u32,
    pub value: u64,
}

impl RegisterWrite {
    const fn new(number: u32, value: u64) -> Self {
        Self { number, value }
    }
}

/// The firmware-level render-pass parameter vector. Field order mirrors
/// the reference driver's declaration order (documentation only — the
/// wire format is the register programs below).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct G17pRenderParameters {
    pub width: u32,
    pub height: u32,
    pub context_base: u64,
    /// Allocation epoch of the trusted execution-context lease, shared by
    /// TA/3D.
    pub context_generation: u8,
    pub tilemap: u64,
    /// Per-layer tiler metadata; empty (equal to `heapmeta`) for a
    /// single-layer target.
    pub layermeta: u64,
    pub heapmeta: u64,
    pub tpc: u64,
    /// Geometry size of the owned TPC subregion, before capacity page
    /// rounding.
    pub tpc_size: u64,
    pub deflake_1: u64,
    pub deflake_2: u64,
    pub deflake_3: u64,
    pub encoder: u64,
    pub ta_status: u64,
    pub fragment_status: u64,
    pub store_pipeline_bind: u64,
    pub store_pipeline: u64,
    pub load_pipeline_bind: u64,
    pub load_pipeline: u64,
    pub partial_store_pipeline_bind: u64,
    pub partial_store_pipeline: u64,
    pub partial_load_pipeline_bind: u64,
    pub partial_load_pipeline: u64,
    pub scissor_array: u64,
    pub depth_bias_array: u64,
    pub aux_fb: u64,
    pub occlusion_query_base: u64,
    pub depth_buffer: u64,
    pub stencil_buffer: u64,
    pub depth_aux_buffer: u64,
    pub stencil_aux_buffer: u64,
    pub depth_stride: u64,
    pub stencil_stride: u64,
    pub depth_aux_stride: u64,
    pub stencil_aux_stride: u64,
    pub depth_clear_value_bits: u32,
    pub stencil_clear_value: u32,
    pub depth_flags: u64,
    /// ZLS control used by every firmware partial-store/load/resume phase.
    pub partial_depth_flags: u64,
    pub depth_dimensions: u64,
    pub merge_upper_x_bits: u32,
    pub merge_upper_y_bits: u32,
    pub layers: u16,
    /// Utile dimensions in pixels, including the sample-layout adjustment.
    pub utile_width: u8,
    pub utile_height: u8,
    pub utile_config: u64,
    pub multisample_control: u64,
    pub ppp_control: u64,
    pub tib_blocks: u64,
    pub tile_config: u64,
    pub aux_fb_flags: u64,
    pub aux_fb_page_count: u64,
    pub cycle: u64,
    pub record_index: u64,
    /// TA event correlation written to 0x1ca10/0x014a1/0x0a349.
    pub lifecycle: u64,
    /// Fragment event correlation written to 0x160e0/0x01499/0x0a341.
    pub fragment_lifecycle: u64,
    pub sampler_array: u64,
    pub sampler_count: u32,
    pub process_empty_tiles: bool,
    pub ta_timestamp_start: u64,
    pub ta_timestamp_end: u64,
    pub fragment_timestamp_start: u64,
    pub fragment_timestamp_end: u64,
    /// Write the VDM control-stream register (0x1c880) as a full GPU
    /// virtual address instead of the native user-process compact form
    /// (diagnostic escape hatch only).
    pub absolute_pointers: bool,
    /// Legacy diagnostic OR-mask for the BG resource-specifier high 17
    /// bits; default zero preserves the userspace mask.
    pub bg_resource_prefix: u64,
    /// Historical opt-in diagnostic changing byte 2 of the USC
    /// private-memory budget qword at TA +0x93d.
    pub native_pm_bytes: bool,
    /// Hardware-buffer ID allocated for this TA command (register 0x1c830;
    /// descriptor +0x18 couples to it exactly).
    pub ta_hardware_buffer_id: u32,
    /// HardwareBufferID of the retained USC private-memory FList shared by
    /// TA and 3D (TA register 0x14308, fragment register 0x14048).
    pub usc_flist_hardware_buffer_id: u32,
    /// Diagnostic capture-value bitmask for fields whose proper inputs are
    /// not modeled yet (0xa5a* values).
    pub native_ta_registers: u32,
    /// Retained GPU-ID diagnostic snapshot.
    pub gpc_perf_state_map: u32,
    /// Low nibble of SGX 0xe01480, copied by native 3D submit to tail
    /// +0x210c.
    pub gpc_perf_state_map_low: u32,
    /// Bit 0 of SGX 0xe0141c, copied by native 3D submit to tail +0x2104.
    pub gpc_perf_state_control: u32,
    /// GPU address of the selected native 0x80 Scene-state entry, or 0.
    pub parameter_buffer: u64,
}

impl G17pRenderParameters {
    /// The reference single-source (rsrc8) parameter set every profile
    /// starts from.
    pub const fn source_rsrc8() -> Self {
        Self {
            width: 64,
            height: 64,
            context_base: 0x0000_0010_0000_0000,
            context_generation: 1,
            tilemap: 0x0000_0010_001b_0000,
            layermeta: 0x0000_0010_001b_5000,
            heapmeta: 0x0000_0010_001b_5000,
            tpc: 0x0000_0010_0024_0000,
            tpc_size: 0x800,
            deflake_1: 0x0000_0010_0006_82a0,
            deflake_2: 0x0000_0010_0006_8020,
            deflake_3: 0x0000_0010_0006_8000,
            encoder: 0x0000_0010_0001_8000,
            ta_status: 0x0000_0010_0007_8000,
            fragment_status: 0x0000_0010_001a_8000,
            store_pipeline_bind: G17P_EOT_RESOURCE_SPEC,
            store_pipeline: G17P_SOURCE_EOT_PIPELINE,
            load_pipeline_bind: G17P_LOAD_RESOURCE_SPEC,
            load_pipeline: G17P_SOURCE_BG_PIPELINE,
            partial_store_pipeline_bind: 0,
            partial_store_pipeline: 0,
            partial_load_pipeline_bind: 0,
            partial_load_pipeline: 0,
            scissor_array: 0x0000_0100_019a_0000,
            depth_bias_array: 0x0000_0100_01af_8000,
            aux_fb: 0x0000_0100_01aa_8000,
            occlusion_query_base: 0,
            depth_buffer: 0,
            stencil_buffer: 0,
            depth_aux_buffer: 0,
            stencil_aux_buffer: 0,
            depth_stride: 0,
            stencil_stride: 0,
            depth_aux_stride: 0,
            stencil_aux_stride: 0,
            depth_clear_value_bits: 0x3f80_0000,
            stencil_clear_value: 0,
            depth_flags: 0,
            partial_depth_flags: 0,
            depth_dimensions: 0,
            merge_upper_x_bits: 0x3cdd_b3d9,
            merge_upper_y_bits: 0x3cdd_b3d9,
            layers: 1,
            utile_width: 32,
            utile_height: 32,
            utile_config: 0xa000,
            multisample_control: 0x88,
            ppp_control: 0x202,
            tib_blocks: 8,
            tile_config: 0x10280,
            aux_fb_flags: 0xc001,
            aux_fb_page_count: 0x10_0000,
            cycle: 0x17_8020,
            record_index: 0x8_0005,
            lifecycle: 0,
            fragment_lifecycle: 0,
            sampler_array: 0,
            sampler_count: 0,
            process_empty_tiles: true,
            ta_timestamp_start: 0xffff_fc20_0002_4c68,
            ta_timestamp_end: 0,
            fragment_timestamp_start: 0xffff_fc20_0002_4c68,
            fragment_timestamp_end: 0xffff_fc20_0002_4c70,
            absolute_pointers: false,
            bg_resource_prefix: 0,
            native_pm_bytes: false,
            ta_hardware_buffer_id: 0,
            usc_flist_hardware_buffer_id: 0,
            native_ta_registers: 0,
            gpc_perf_state_map: 0,
            gpc_perf_state_map_low: 0,
            gpc_perf_state_control: 0,
            parameter_buffer: 0,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Geometry {
    tiles_x: u64,
    tiles_y: u64,
    size1: u64,
    size2: u64,
    size3: u64,
    x_blocks: u64,
    y_blocks: u64,
    screen: u64,
    pixels: u64,
    macro_size: u64,
}

const fn align(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

fn geometry(parameters: &G17pRenderParameters) -> Result<Geometry, RenderBuildError> {
    if parameters.width == 0 || parameters.height == 0 {
        return Err(RenderBuildError::ZeroDimensions);
    }
    if parameters.layers == 0 || parameters.layers > 2048 {
        return Err(RenderBuildError::LayerCountOutOfRange);
    }

    let width = parameters.width as u64;
    let height = parameters.height as u64;
    let tiles_x = (width + TILE_WIDTH - 1) / TILE_WIDTH;
    let tiles_y = (height + TILE_HEIGHT - 1) / TILE_HEIGHT;
    let (utile_width, utile_height) = (parameters.utile_width, parameters.utile_height);
    if !matches!((utile_width, utile_height), (32, 32) | (32, 16) | (16, 16)) {
        return Err(RenderBuildError::UtileDimensions);
    }
    let utiles_per_tile_x = TILE_WIDTH / utile_width as u64;
    let utiles_per_tile_y = TILE_HEIGHT / utile_height as u64;
    // The UAPI's utile height already halves at four samples. Use the
    // actual dimensions once; a second sample-count factor overallocates
    // tile lists and publishes a macro size that disagrees with the
    // native register set.
    let utiles_per_tile = utiles_per_tile_x * utiles_per_tile_y;
    let mtile_x1 = align((tiles_x + MACRO_TILES_X - 1) / MACRO_TILES_X, 4);
    let mtile_y1 = align((tiles_y + MACRO_TILES_Y - 1) / MACRO_TILES_Y, 4);
    let mtile_x2 = 2 * mtile_x1;
    let mtile_x3 = 3 * mtile_x1;
    let mtile_y2 = 2 * mtile_y1;
    let mtile_y3 = 3 * mtile_y1;
    let mtile_stride = mtile_x1 * mtile_y1;
    let size1 = (REGION_ENTRY_SIZE * mtile_stride * utiles_per_tile + 3) / 4;

    Ok(Geometry {
        tiles_x,
        tiles_y,
        size1,
        size2: mtile_stride,
        size3: 2 * mtile_stride * utiles_per_tile,
        x_blocks: mtile_x3 | (mtile_x2 << 9) | (mtile_x1 << 18),
        y_blocks: mtile_y3 | (mtile_y2 << 9) | (mtile_y1 << 18),
        screen: ((tiles_y - 1) << 12) | (tiles_x - 1),
        pixels: (width - 1) | ((height - 1) << 16),
        macro_size: mtile_y1 * utiles_per_tile_y | ((mtile_x1 * utiles_per_tile_x) << 16),
    })
}

/// Context-relative offset. ALWAYS relative — a real Metal render pass on
/// this chip writes small offsets into the tilemap/TPC/heapmeta registers,
/// not addresses.
fn ta_resource_offset(
    parameters: &G17pRenderParameters,
    address: u64,
) -> Result<u64, RenderBuildError> {
    address
        .checked_sub(parameters.context_base)
        .ok_or(RenderBuildError::AddressBeforeContext)
}

/// Compact user/GART address consumed by the TA register and descriptor
/// fields (offset from `G17P_USER_BASE`, representable in 32 bits).
fn ta_user_offset(address: u64) -> Result<u64, RenderBuildError> {
    let offset = address
        .checked_sub(G17P_USER_BASE)
        .ok_or(RenderBuildError::UserAddressOutOfRange)?;
    if offset > u32::MAX as u64 {
        return Err(RenderBuildError::UserAddressOutOfRange);
    }
    Ok(offset)
}

fn vdm_user_offset(address: u64) -> Result<u64, RenderBuildError> {
    let offset = address
        .checked_sub(G17P_USER_BASE)
        .ok_or(RenderBuildError::VdmAddressOutOfRange)?;
    if offset >= G17P_VDM_USER_WINDOW_SIZE {
        return Err(RenderBuildError::VdmAddressOutOfRange);
    }
    Ok(offset)
}

/// The G17P TA register program (73 writes).
pub fn build_ta_registers(
    p: &G17pRenderParameters,
) -> Result<[RegisterWrite; TA_REGISTER_COUNT], RenderBuildError> {
    build_ta_registers_for_work_key(p, render_work_key(1, 0))
}

fn build_ta_registers_for_work_key(
    p: &G17pRenderParameters,
    work_key: u64,
) -> Result<[RegisterWrite; TA_REGISTER_COUNT], RenderBuildError> {
    let g = geometry(p)?;
    let tilemap = ta_resource_offset(p, p.tilemap)?;
    let layermeta = ta_resource_offset(p, p.layermeta)?;
    let heapmeta = ta_resource_offset(p, p.heapmeta)?;
    let tpc = ta_resource_offset(p, p.tpc)?;
    let deflake_1 = ta_user_offset(p.deflake_1)?;
    let deflake_2 = ta_user_offset(p.deflake_2)?;
    let deflake_3 = ta_user_offset(p.deflake_3)?;
    // The VDM control stream is the one pointer not relative to the
    // driver-private `context_base`: macOS lowers the task VA to a
    // task-relative offset and maps the backing at 0x1000000000 + offset
    // in the GART window. Bit 39 selects the upper UAT root; refuse an
    // offset that would silently change roots.
    let encoder = if p.absolute_pointers {
        p.encoder
    } else {
        vdm_user_offset(p.encoder)?
    };
    // generateTARegisterListG16Common: the layer count less one with bit
    // 15, plus bit 14 and a process-empty-tiles select for a layered
    // target. The pipe mirror 0x1c9e8 keeps only the layered bit and the
    // count.
    let mut layer_mode = 0x8000 | (p.layers as u64 - 1);
    if p.layers > 1 {
        layer_mode |= 0x4000
            | if p.process_empty_tiles {
                0x2000
            } else {
                0x1000
            };
    }

    Ok([
        RegisterWrite::new(0x01748, 1),
        // Native N=1 uses 0x200 and N=2 uses 0x0. The one-layer source
        // profile selects the N=1 value, matching descriptor byte +0x789.
        RegisterWrite::new(0x10141, 0x200),
        RegisterWrite::new(0x1c039, tilemap),
        RegisterWrite::new(0x1c9c8, tilemap),
        RegisterWrite::new(0x1c0a1, tpc),
        RegisterWrite::new(0x1c031, heapmeta | 0x8000_0000_0000_0000),
        RegisterWrite::new(0x1c9c0, heapmeta | 0x8000_0000_0000_0000),
        RegisterWrite::new(0x1c051, 0x003a_0012_006b_0003),
        RegisterWrite::new(0x1c061, 1),
        RegisterWrite::new(0x10149, p.utile_config),
        RegisterWrite::new(0x10139, p.multisample_control),
        RegisterWrite::new(0x10111, deflake_1),
        RegisterWrite::new(0x1c9b0, deflake_1),
        RegisterWrite::new(0x10119, deflake_2),
        RegisterWrite::new(0x1c9b8, deflake_2),
        RegisterWrite::new(0x1c958, 1),
        RegisterWrite::new(0x1c950, deflake_3 | 0x0004_0000_0000_0000),
        RegisterWrite::new(0x1c930, 0),
        RegisterWrite::new(0x1c880, encoder),
        RegisterWrite::new(0x1c079, layermeta),
        RegisterWrite::new(0x1c9d8, layermeta),
        RegisterWrite::new(0x10151, 0),
        RegisterWrite::new(0x1c199, 0),
        RegisterWrite::new(0x1c1a1, 0),
        RegisterWrite::new(0x1c1a9, 0),
        RegisterWrite::new(0x1c1b1, 0),
        RegisterWrite::new(0x1c1b9, 0),
        RegisterWrite::new(0x1c8f8, 0x8860),
        RegisterWrite::new(0x1c0b1, g.size1),
        RegisterWrite::new(0x1c850, g.size1),
        // Silicon holds 0x10131 at 0x88 at ONE, TWO and FOUR samples while
        // 0x10139 carries the real sample position table. Driving this
        // from multisample_control would write the position table here,
        // which Apple never does.
        RegisterWrite::new(0x10131, 0x88),
        RegisterWrite::new(0x10121, p.ppp_control),
        RegisterWrite::new(0x10129, g.pixels),
        RegisterWrite::new(0x101b9, g.screen),
        RegisterWrite::new(0x1c069, g.x_blocks),
        RegisterWrite::new(0x1c071, g.y_blocks),
        RegisterWrite::new(0x1c081, g.size2),
        RegisterWrite::new(0x1c0a9, g.size3),
        RegisterWrite::new(0x10171, 0x100),
        RegisterWrite::new(0x10169, layer_mode),
        RegisterWrite::new(0x0a309, 0),
        RegisterWrite::new(0x1c8e0, u64::MAX),
        RegisterWrite::new(0x1c8e8, u64::MAX),
        RegisterWrite::new(0x1c898, 0),
        RegisterWrite::new(0x101e1, 0x1c),
        RegisterWrite::new(0x1c9e8, layer_mode & 0x47ff),
        RegisterWrite::new(0x1a099, 0),
        RegisterWrite::new(0x1a0a1, 0),
        RegisterWrite::new(0x1a069, 0),
        RegisterWrite::new(0x1a071, 0),
        RegisterWrite::new(0x1a0c9, 0),
        RegisterWrite::new(0x1a0d1, 0),
        RegisterWrite::new(0x101c9, 0),
        RegisterWrite::new(0x0d471, 0),
        RegisterWrite::new(0x1a0f1, 8),
        RegisterWrite::new(0x10799, 0xff_0000),
        // Native sources this from AGXHardwareBufferIDManager; neither a
        // PBDesc ring index nor a capture-stable literal.
        RegisterWrite::new(0x1c830, p.ta_hardware_buffer_id as u64),
        RegisterWrite::new(0x1ca30, p.cycle),
        RegisterWrite::new(0x16c39, p.cycle),
        RegisterWrite::new(0x1c910, p.record_index),
        // Native derives the high word from the TA AGXUMADataRec PTC/DUPM
        // maximum. Follow the kext's exact zero-source fallback
        // 0x60_0040_0020; bit 1 retains a workload-derived value as a
        // diagnostic only.
        RegisterWrite::new(
            0x0a5a1,
            if p.native_ta_registers & 2 != 0 {
                0x0000_00fe_0040_0020
            } else {
                0x0000_0060_0040_0020
            },
        ),
        RegisterWrite::new(0x0d419, 0x0000_0002_0000_0001),
        RegisterWrite::new(0x1ca10, p.lifecycle),
        RegisterWrite::new(0x014a1, p.lifecycle),
        RegisterWrite::new(0x0a349, p.lifecycle),
        RegisterWrite::new(0x10209, work_key),
        RegisterWrite::new(0x1c9f0, work_key),
        RegisterWrite::new(0x14320, work_key),
        // AGXTACommandDescriptor::prepare receives the shared USC FList ID
        // through descriptor +0x1410.
        RegisterWrite::new(0x14308, p.usc_flist_hardware_buffer_id as u64),
        RegisterWrite::new(0x14318, p.ta_status | 1),
        RegisterWrite::new(0x01740, 1),
        RegisterWrite::new(0x1c880, deflake_1),
        RegisterWrite::new(0x1c898, 1),
    ])
}

/// The G17P fragment (3D) register program (89 writes).
pub fn build_fragment_registers(
    p: &G17pRenderParameters,
) -> Result<[RegisterWrite; FRAGMENT_REGISTER_COUNT], RenderBuildError> {
    build_fragment_registers_for_work_key(p, render_work_key(1, 1))
}

fn build_fragment_registers_for_work_key(
    p: &G17pRenderParameters,
    work_key: u64,
) -> Result<[RegisterWrite; FRAGMENT_REGISTER_COUNT], RenderBuildError> {
    let g = geometry(p)?;
    let tile_state = 0x3717f
        | ((g.tiles_x - 1) << 44)
        | ((g.tiles_y - 1) << 53)
        | 0x20_0000_0000
        | (if p.layers > 1 { 0x1_0000_0000 } else { 0 })
        | ((p.utile_config & 0xf000) << 28);

    Ok([
        RegisterWrite::new(0x01739, 1),
        RegisterWrite::new(0x10009, p.utile_config),
        RegisterWrite::new(0x15379, p.store_pipeline_bind),
        RegisterWrite::new(0x15381, p.store_pipeline),
        RegisterWrite::new(0x15369, p.load_pipeline_bind),
        RegisterWrite::new(0x15371, p.load_pipeline),
        RegisterWrite::new(0x15131, p.merge_upper_x_bits as u64),
        RegisterWrite::new(0x15139, p.merge_upper_y_bits as u64),
        RegisterWrite::new(0x100a1, 0),
        RegisterWrite::new(0x15069, 0),
        RegisterWrite::new(0x15071, 0),
        RegisterWrite::new(0x16058, 0),
        RegisterWrite::new(0x10019, p.multisample_control),
        RegisterWrite::new(0x100b1, g.macro_size),
        RegisterWrite::new(0x16030, g.macro_size),
        RegisterWrite::new(0x100d9, g.screen),
        RegisterWrite::new(0x0a301, 0),
        RegisterWrite::new(0x10791, 0xff_0200),
        RegisterWrite::new(0x16098, p.heapmeta),
        RegisterWrite::new(0x15109, p.scissor_array),
        RegisterWrite::new(0x15101, p.depth_bias_array),
        RegisterWrite::new(0x15021, p.aux_fb_flags),
        RegisterWrite::new(0x15211, ((p.height as u64) << 32) | p.width as u64),
        RegisterWrite::new(0x15049, p.aux_fb_page_count),
        RegisterWrite::new(0x10051, p.tib_blocks),
        RegisterWrite::new(0x15321, p.depth_dimensions),
        RegisterWrite::new(0x15301, p.depth_clear_value_bits as u64),
        RegisterWrite::new(0x15309, (p.stencil_clear_value | 0x300) as u64),
        RegisterWrite::new(0x15311, p.occlusion_query_base),
        RegisterWrite::new(0x15319, p.depth_flags),
        RegisterWrite::new(0x15349, 0x0404_0404),
        RegisterWrite::new(0x15351, 0),
        RegisterWrite::new(0x15329, p.depth_buffer),
        RegisterWrite::new(0x15331, p.depth_buffer),
        RegisterWrite::new(0x15339, p.stencil_buffer),
        RegisterWrite::new(0x15341, p.stencil_buffer),
        RegisterWrite::new(0x15231, 0),
        RegisterWrite::new(0x15221, 0),
        RegisterWrite::new(0x15239, 0),
        RegisterWrite::new(0x15229, 0),
        RegisterWrite::new(0x15401, p.depth_stride),
        RegisterWrite::new(0x15421, p.depth_stride),
        RegisterWrite::new(0x15409, p.stencil_stride),
        RegisterWrite::new(0x15429, p.stencil_stride),
        RegisterWrite::new(0x153c1, p.depth_aux_buffer),
        RegisterWrite::new(0x15411, p.depth_aux_stride),
        RegisterWrite::new(0x153c9, p.depth_aux_buffer),
        RegisterWrite::new(0x15431, p.depth_aux_stride),
        RegisterWrite::new(0x153d1, p.stencil_aux_buffer),
        RegisterWrite::new(0x15419, p.stencil_aux_stride),
        RegisterWrite::new(0x153d9, p.stencil_aux_buffer),
        RegisterWrite::new(0x15439, p.stencil_aux_stride),
        RegisterWrite::new(0x16429, p.tilemap),
        RegisterWrite::new(0x16060, p.layermeta),
        RegisterWrite::new(0x16431, (4 * g.size1) << 24),
        RegisterWrite::new(0x10039, p.tile_config),
        RegisterWrite::new(0x16020, 0),
        RegisterWrite::new(0x16451, 0),
        RegisterWrite::new(0x15359, 0),
        RegisterWrite::new(0x100b8, 0x8860),
        RegisterWrite::new(0x16461, p.aux_fb),
        RegisterWrite::new(0x16090, p.aux_fb),
        RegisterWrite::new(0x101e9, 0x1c),
        RegisterWrite::new(0x160a8, 0),
        RegisterWrite::new(0x16068, tile_state),
        RegisterWrite::new(0x1a0a9, 0),
        RegisterWrite::new(0x1a0b1, 0),
        RegisterWrite::new(0x1a079, 0),
        RegisterWrite::new(0x1a081, 0),
        RegisterWrite::new(0x1a0d9, 0),
        RegisterWrite::new(0x1a0e1, 0),
        RegisterWrite::new(0x101c1, 0),
        RegisterWrite::new(0x0d469, 0),
        RegisterWrite::new(0x1a0f9, 8),
        // Fragment analog of TA 0x0a5a1; exact 0x60 zero-source fallback,
        // bit 3 retains a captured workload-derived value as diagnostic.
        RegisterWrite::new(
            0x0a5a9,
            if p.native_ta_registers & 8 != 0 {
                0x0000_00d5_0040_0020
            } else {
                0x0000_0060_0040_0020
            },
        ),
        RegisterWrite::new(0x0d429, 0x0000_0002_0000_0001),
        RegisterWrite::new(0x160e0, p.fragment_lifecycle),
        RegisterWrite::new(0x01499, p.fragment_lifecycle),
        RegisterWrite::new(0x0a341, p.fragment_lifecycle),
        // The fragment must use the same parameter-buffer owner as TA
        // 1c830 (host descriptor field, not the raw command).
        RegisterWrite::new(0x1c838, p.ta_hardware_buffer_id as u64),
        RegisterWrite::new(0x1ca28, p.cycle),
        RegisterWrite::new(0x10211, work_key),
        RegisterWrite::new(0x10420, work_key),
        // generate3DRegisterList ORs the USC FList owner's ID with an
        // optional GART payload and feature bit (neither present here).
        RegisterWrite::new(0x14048, p.usc_flist_hardware_buffer_id as u64),
        RegisterWrite::new(0x14080, p.fragment_status | 1),
        RegisterWrite::new(0x01731, 1),
        RegisterWrite::new(0x16020, 1),
        RegisterWrite::new(0x16020, 0),
        RegisterWrite::new(0x16068, 0x4_0000),
    ])
}

/// Firmware partial-store phase program.
pub fn partial_store_registers(
    p: &G17pRenderParameters,
) -> [RegisterWrite; PARTIAL_STORE_REGISTER_COUNT] {
    [
        RegisterWrite::new(0x15379, p.partial_store_pipeline_bind),
        RegisterWrite::new(0x15381, p.partial_store_pipeline),
        RegisterWrite::new(0x10039, p.tile_config),
        RegisterWrite::new(0x15359, 0x20),
        RegisterWrite::new(0x15331, p.depth_buffer),
        RegisterWrite::new(0x153c9, p.depth_aux_buffer),
        RegisterWrite::new(0x15341, p.stencil_buffer),
        RegisterWrite::new(0x153d9, p.stencil_aux_buffer),
        RegisterWrite::new(0x15421, p.depth_stride),
        RegisterWrite::new(0x15431, p.depth_aux_stride),
        RegisterWrite::new(0x15429, p.stencil_stride),
        RegisterWrite::new(0x15439, p.stencil_aux_stride),
        RegisterWrite::new(0x15221, 0),
        RegisterWrite::new(0x15229, 0),
        RegisterWrite::new(0x15319, p.partial_depth_flags),
        RegisterWrite::new(0x15349, 0x0404_0404),
    ]
}

/// Firmware partial-resume phase program.
pub fn partial_resume_registers(
    p: &G17pRenderParameters,
) -> [RegisterWrite; PARTIAL_RESUME_REGISTER_COUNT] {
    [
        RegisterWrite::new(0x15379, p.partial_store_pipeline_bind),
        RegisterWrite::new(0x15381, p.partial_store_pipeline),
        RegisterWrite::new(0x15369, p.partial_load_pipeline_bind),
        RegisterWrite::new(0x15371, p.partial_load_pipeline),
        RegisterWrite::new(0x10039, p.tile_config & 0xffff),
        RegisterWrite::new(0x15359, 0x20),
        RegisterWrite::new(0x15331, p.depth_buffer),
        RegisterWrite::new(0x153c9, p.depth_aux_buffer),
        RegisterWrite::new(0x15341, p.stencil_buffer),
        RegisterWrite::new(0x153d9, p.stencil_aux_buffer),
        RegisterWrite::new(0x15421, p.depth_stride),
        RegisterWrite::new(0x15431, p.depth_aux_stride),
        RegisterWrite::new(0x15429, p.stencil_stride),
        RegisterWrite::new(0x15439, p.stencil_aux_stride),
        RegisterWrite::new(0x15221, 0),
        RegisterWrite::new(0x15229, 0),
        RegisterWrite::new(0x15309, (p.stencil_clear_value | 0x300) as u64),
        RegisterWrite::new(0x15329, p.depth_buffer),
        RegisterWrite::new(0x153c1, p.depth_aux_buffer),
        RegisterWrite::new(0x15339, p.stencil_buffer),
        RegisterWrite::new(0x153d1, p.stencil_aux_buffer),
        RegisterWrite::new(0x15319, p.partial_depth_flags),
        RegisterWrite::new(0x15349, 0x0404_0404),
    ]
}

/// Firmware partial-load phase program.
pub fn partial_load_registers(
    p: &G17pRenderParameters,
) -> [RegisterWrite; PARTIAL_LOAD_REGISTER_COUNT] {
    [
        RegisterWrite::new(0x15369, p.partial_load_pipeline_bind),
        RegisterWrite::new(0x15371, p.partial_load_pipeline),
        RegisterWrite::new(0x10039, p.tile_config & 0xffff),
        RegisterWrite::new(0x15309, (p.stencil_clear_value | 0x300) as u64),
        RegisterWrite::new(0x15329, p.depth_buffer),
        RegisterWrite::new(0x153c1, p.depth_aux_buffer),
        RegisterWrite::new(0x15339, p.stencil_buffer),
        RegisterWrite::new(0x153d1, p.stencil_aux_buffer),
        RegisterWrite::new(0x15319, p.partial_depth_flags),
        RegisterWrite::new(0x15349, 0x0404_0404),
    ]
}

pub(crate) fn put_u8(raw: &mut [u8], offset: usize, value: u8) {
    raw[offset] = value;
}

pub(crate) fn put_u16(raw: &mut [u8], offset: usize, value: u16) {
    raw[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u32(raw: &mut [u8], offset: usize, value: u32) {
    raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u64(raw: &mut [u8], offset: usize, value: u64) {
    raw[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn encode_registers(raw: &mut [u8], offset: usize, registers: &[RegisterWrite]) {
    for (index, register) in registers.iter().enumerate() {
        let entry = offset + index * REGISTER_BYTES;
        put_u32(raw, entry, register.number);
        put_u64(raw, entry + 4, register.value);
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RenderDescriptorKind {
    Tiling,
    Fragment,
}

/// The four object addresses every descriptor references.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct RenderDescriptorObjects {
    pub record_a: u64,
    pub shared: u64,
    pub record_b: u64,
    pub zero: u64,
}

/// Per-submission descriptor metadata.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct RenderDescriptorMetadata {
    pub context_id: u32,
    pub submission_ordinal: u64,
    /// Monotonic state tag allocated by the command buffer's 36-entry
    /// state ring; only its low six bits reach the stage work key.
    pub command_buffer_state_word: u32,
    /// TA HardwareBufferID copied to firmware descriptor +0x18; couples to
    /// register 0x1c830 exactly.
    pub ta_hardware_buffer_id: u32,
    pub submit_sequence: u64,
}

/// Native's TA/3D register-list producer couples the command-buffer state
/// tag to the descriptor's allocated application-GART context.
pub(crate) const fn render_work_key(context_id: u32, command_buffer_state_word: u32) -> u64 {
    ((context_id as u64) << 8) | ((command_buffer_state_word & 0x3f) as u64)
}

fn descriptor_work_ordinal(ordinal: u64) -> u32 {
    (ordinal as u32).wrapping_add((ordinal / 2) as u32)
}

fn write_common_descriptor(
    kind: RenderDescriptorKind,
    objects: RenderDescriptorObjects,
    metadata: RenderDescriptorMetadata,
    registers: &[RegisterWrite],
    raw: &mut [u8],
) {
    let (selector, pointers, register_offset, pointer_gap) = match kind {
        RenderDescriptorKind::Tiling => (0u32, 0x10usize, 0x60usize, 8usize),
        RenderDescriptorKind::Fragment => (1u32, 0x20usize, 0xa0usize, 0usize),
    };
    put_u32(raw, 0, selector);
    put_u64(raw, 4, metadata.submit_sequence);
    put_u32(raw, 0x0c, metadata.context_id);

    let addresses = [
        objects.record_a,
        objects.shared,
        objects.record_b,
        objects.zero,
    ];
    let mut offset = pointers;
    for (index, address) in addresses.iter().enumerate() {
        put_u64(raw, offset, *address);
        offset += 8;
        if index == 0 {
            offset += pointer_gap;
        }
    }
    encode_registers(raw, register_offset, registers);

    let work = descriptor_work_ordinal(metadata.submission_ordinal);
    if kind == RenderDescriptorKind::Tiling {
        put_u32(raw, 0x18, metadata.ta_hardware_buffer_id);
        put_u32(raw, 0x48, work);
    }
}

/// Build the TA (tiling) firmware descriptor base (0x9c0 bytes).
pub fn build_ta_descriptor_base(
    parameters: &G17pRenderParameters,
    objects: RenderDescriptorObjects,
    metadata: RenderDescriptorMetadata,
    registers: &[RegisterWrite],
    raw: &mut [u8],
) -> Result<(), RenderBuildError> {
    if raw.len() < TA_DESCRIPTOR_SIZE {
        return Err(RenderBuildError::BufferTooSmall);
    }
    if registers.is_empty() || registers.len() > (0x660 - 0x60) / REGISTER_BYTES {
        return Err(RenderBuildError::BufferTooSmall);
    }
    raw[..TA_DESCRIPTOR_SIZE].fill(0);
    write_common_descriptor(
        RenderDescriptorKind::Tiling,
        objects,
        metadata,
        registers,
        raw,
    );

    // Generated for every native TA command; firmware reads +38 and
    // +3a/+3c to select the corresponding embedded RCE boundaries.
    put_u16(raw, 0x38, (TA_REGISTER_COUNT - 2) as u16);
    put_u16(raw, 0x3a, TA_REGISTER_COUNT as u16);
    put_u16(raw, 0x3c, TA_REGISTER_COUNT as u16);

    let deflake = ta_user_offset(parameters.deflake_1)?;
    let sampler_max = if parameters.sampler_count == 0 {
        0
    } else {
        parameters.sampler_count + 1
    };
    put_u32(
        raw,
        0x0768,
        (((registers.len() * REGISTER_BYTES) as u32) << 16) | registers.len() as u32,
    );
    put_u64(raw, 0x0780, parameters.tpc);
    // Native copies RTMemory's geometry-derived TPC size beside its pointer
    // on every submission.
    put_u64(raw, 0x0788, parameters.tpc_size);
    put_u32(raw, 0x07d6, deflake as u32);
    put_u32(raw, 0x0876, u32::MAX);
    put_u64(raw, 0x087a, parameters.sampler_array);
    put_u32(raw, 0x0882, parameters.sampler_count);
    put_u32(raw, 0x0886, sampler_max);
    // Present in 436/438 valid G17P TA records; belongs to the TA
    // output/activation tail.
    put_u32(raw, 0x0892, 1);
    put_u8(raw, 0x0932, 0x44);
    put_u8(raw, 0x093c, 1);
    put_u8(raw, 0x094d, parameters.context_generation);
    put_u64(raw, 0x08fe, parameters.ta_timestamp_start);
    put_u64(raw, 0x0906, parameters.ta_timestamp_end);
    // +0x090e/+0x0916 are caller-visible timestamp destinations; firmware
    // writes them only inside its timestamp aperture, so they stay zero.
    // These fields are deliberately unaligned in the native 0x9c0-byte
    // command layout.
    put_u32(raw, 0x086e, (parameters.lifecycle >> 32) as u32);
    put_u64(raw, 0x08ce, parameters.lifecycle as u32 as u64);
    Ok(())
}

fn put_embedded_registers(
    raw: &mut [u8],
    header_offset: usize,
    program_offset: usize,
    registers: &[RegisterWrite],
) {
    let bytes = registers.len() * REGISTER_BYTES;
    put_u32(
        raw,
        header_offset,
        ((bytes as u32) << 16) | registers.len() as u32,
    );
    encode_registers(raw, program_offset, registers);
}

/// The fragment descriptor embeds four register programs.
pub struct G17pFragmentRegisters<'a> {
    pub main: &'a [RegisterWrite],
    pub store: &'a [RegisterWrite],
    pub resume: &'a [RegisterWrite],
    pub load: &'a [RegisterWrite],
}

/// Build the fragment (3D) firmware descriptor base (0x2240 bytes).
pub fn build_fragment_descriptor_base(
    parameters: &G17pRenderParameters,
    objects: RenderDescriptorObjects,
    metadata: RenderDescriptorMetadata,
    programs: G17pFragmentRegisters<'_>,
    raw: &mut [u8],
) -> Result<(), RenderBuildError> {
    if raw.len() < FRAGMENT_DESCRIPTOR_SIZE {
        return Err(RenderBuildError::BufferTooSmall);
    }
    if programs.main.is_empty()
        || programs.main.len() > (0x6a0 - 0xa0) / REGISTER_BYTES
        || programs.store.len() > (0xec0 - 0x7c0) / REGISTER_BYTES
        || programs.resume.len() > (0x15e0 - 0xee0) / REGISTER_BYTES
        || programs.load.len() > (0x1d00 - 0x1600) / REGISTER_BYTES
    {
        return Err(RenderBuildError::BufferTooSmall);
    }
    raw[..FRAGMENT_DESCRIPTOR_SIZE].fill(0);
    let geometry = geometry(parameters)?;
    let register_count = programs.main.len();
    write_common_descriptor(
        RenderDescriptorKind::Fragment,
        objects,
        metadata,
        programs.main,
        raw,
    );

    put_u64(raw, 0x40, parameters.tilemap);
    put_u64(raw, 0x48, parameters.multisample_control);
    // Native copies the render target's sample count into every fragment
    // descriptor at +0x50; the UAPI encodes log2(samples) in UTILE_CONFIG
    // bits [1:0].
    put_u32(raw, 0x50, 1u32 << (parameters.utile_config & 3));
    put_u32(raw, 0x54, geometry.macro_size as u32);
    put_u32(raw, 0x68, parameters.merge_upper_x_bits);
    put_u32(raw, 0x6c, parameters.merge_upper_y_bits);
    put_u64(raw, 0x78, geometry.tiles_x * geometry.tiles_y);

    // RCE boundaries belong to every command. The fixed recipe ends with
    // 01731=1, 16020=1, 16020=0, 16068=40000.
    put_u16(raw, 0x80, (register_count - 3) as u16);
    put_u16(raw, 0x82, (register_count - 2) as u16);
    put_u16(raw, 0x84, (register_count - 2) as u16);
    put_u16(raw, 0x88, register_count as u16);

    put_u32(
        raw,
        0x07a8,
        (((register_count * REGISTER_BYTES) as u32) << 16) | register_count as u32,
    );
    put_embedded_registers(raw, 0x0ec8, 0x07c0, programs.store);
    put_embedded_registers(raw, 0x15e8, 0x0ee0, programs.resume);
    put_embedded_registers(raw, 0x1d08, 0x1600, programs.load);

    put_u64(raw, 0x1d20, parameters.depth_bias_array);
    put_u64(raw, 0x1d30, parameters.scissor_array);
    put_u64(raw, 0x1d40, parameters.occlusion_query_base);
    put_u64(raw, 0x1e78, parameters.load_pipeline_bind);
    put_u64(raw, 0x1e80, parameters.load_pipeline);
    put_u64(raw, 0x1ea8, parameters.partial_load_pipeline_bind);
    put_u64(raw, 0x1eb0, parameters.partial_load_pipeline);
    put_u32(raw, 0x1ec0, 0x0404_0404);
    put_u64(raw, 0x1f38, parameters.tib_blocks);
    put_u64(raw, 0x1f40, parameters.aux_fb_flags);
    put_u32(raw, 0x1f48, parameters.width);
    put_u32(raw, 0x1f4c, parameters.height);
    put_u64(raw, 0x1f50, parameters.aux_fb_page_count);
    put_u64(raw, 0x1f58, parameters.tile_config);
    put_u32(raw, 0x1f78, parameters.store_pipeline_bind as u32);
    put_u64(raw, 0x1f7c, parameters.store_pipeline);
    put_u32(raw, 0x1f98, parameters.partial_store_pipeline_bind as u32);
    put_u64(raw, 0x1f9c, parameters.partial_store_pipeline);
    put_u32(raw, 0x1fa8, parameters.depth_clear_value_bits);
    put_u64(raw, 0x1fac, (parameters.tib_blocks << 33) | 0x300);
    // Memoryless-render policy stays clear (the admitted render UAPI
    // represents memory-backed resources only).
    put_u8(raw, 0x2100, 0);
    // Exact G17P tail copied by AGX3DChannelSKSM::submitBuffer.
    put_u32(raw, 0x2104, parameters.gpc_perf_state_control);
    put_u32(raw, 0x2108, (parameters.fragment_lifecycle >> 32) as u32);
    put_u32(raw, 0x210c, parameters.gpc_perf_state_map_low);
    put_u32(raw, 0x2110, G17P_FRAGMENT_TAIL_SETUP_WORD);
    // Native submitBuffer zeros +0x2114..+0x2123; the first two following
    // flag lanes reproduce the working Neo shared-runtime snapshot.
    put_u32(
        raw,
        0x2124,
        G17P_NEO_FRAGMENT_SHARED_RUNTIME_FLAG_SNAPSHOT[0],
    );
    put_u32(
        raw,
        0x2128,
        G17P_NEO_FRAGMENT_SHARED_RUNTIME_FLAG_SNAPSHOT[1],
    );
    put_u64(raw, 0x2168, parameters.fragment_lifecycle as u32 as u64);
    put_u64(raw, 0x2198, parameters.fragment_timestamp_start);
    put_u64(raw, 0x21a0, parameters.fragment_timestamp_end);
    // +0x21a8/+0x21b0: caller-visible destinations, zero as in the TA
    // record.
    put_u8(raw, 0x21cc, 0x53);
    put_u8(raw, 0x21d6, 1);
    put_u8(raw, 0x21e7, parameters.context_generation);
    put_u8(raw, 0x2208, 1);
    put_u8(raw, 0x220c, 1);
    put_u8(raw, 0x222d, g17p_frg_hwdsid_mode());
    Ok(())
}

/// FRG +0x222d mode byte: Linux has always written 1; all 160 native light
/// FRG captures hold 0.
fn g17p_frg_hwdsid_mode() -> u8 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle_params() -> G17pRenderParameters {
        crate::render::profile::triangle_parameters().0
    }

    #[test]
    fn geometry_for_256x256_matches_the_reference() {
        let p = triangle_params();
        let g = geometry(&p).unwrap();
        assert_eq!((g.tiles_x, g.tiles_y), (8, 8));
        // 256x256, 32x32 tile, 32x32 utile: 8x8 tiles -> macro grid 2x2,
        // aligned up to 4x4.
        assert_eq!(g.macro_size, 4 | (4 << 16));
        assert_eq!(g.pixels, 255 | (255 << 16));
        assert_eq!(g.screen, (7 << 12) | 7);
    }

    #[test]
    fn register_programs_have_the_pinned_counts() {
        let p = triangle_params();
        assert_eq!(build_ta_registers(&p).unwrap().len(), 73);
        assert_eq!(build_fragment_registers(&p).unwrap().len(), 89);
        assert_eq!(partial_store_registers(&p).len(), 16);
        assert_eq!(partial_resume_registers(&p).len(), 23);
        assert_eq!(partial_load_registers(&p).len(), 10);
    }

    #[test]
    fn ta_registers_use_relative_offsets() {
        let p = triangle_params();
        let registers = build_ta_registers(&p).unwrap();
        // tilemap/TPC/heapmeta are context-relative offsets, never VAs.
        let tilemap = registers.iter().find(|r| r.number == 0x1c039).unwrap();
        assert_eq!(tilemap.value, p.tilemap - p.context_base);
        let tpc = registers.iter().find(|r| r.number == 0x1c0a1).unwrap();
        assert_eq!(tpc.value, p.tpc - p.context_base);
        // The VDM encoder is a GART-window offset.
        let encoder = registers
            .iter()
            .filter(|r| r.number == 0x1c880)
            .next()
            .unwrap();
        assert_eq!(encoder.value, p.encoder - G17P_USER_BASE);
    }

    #[test]
    fn descriptor_sizes_and_boundaries() {
        let p = triangle_params();
        let registers = build_ta_registers(&p).unwrap();
        let mut ta = [0u8; TA_DESCRIPTOR_SIZE];
        let objects = RenderDescriptorObjects {
            record_a: 0x1000,
            shared: 0x2000,
            record_b: 0x3000,
            zero: 0x4000,
        };
        let metadata = RenderDescriptorMetadata {
            context_id: 1,
            submission_ordinal: 0,
            command_buffer_state_word: 0,
            ta_hardware_buffer_id: 0,
            submit_sequence: 1,
        };
        build_ta_descriptor_base(&p, objects, metadata, &registers, &mut ta).unwrap();
        // RCE boundaries for the common program.
        assert_eq!(u16::from_le_bytes(ta[0x38..0x3a].try_into().unwrap()), 71);
        assert_eq!(u16::from_le_bytes(ta[0x3a..0x3c].try_into().unwrap()), 73);
        // Register-program header at +0x768: (bytes << 16) | count.
        let header = u32::from_le_bytes(ta[0x768..0x76c].try_into().unwrap());
        assert_eq!(header, ((73 * 12) << 16) | 73);
        // Too-small buffer is refused.
        let mut small = [0u8; 16];
        assert_eq!(
            build_ta_descriptor_base(&p, objects, metadata, &registers, &mut small),
            Err(RenderBuildError::BufferTooSmall)
        );
    }

    #[test]
    fn fragment_descriptor_embeds_four_programs() {
        let p = triangle_params();
        let main = build_fragment_registers(&p).unwrap();
        let store = partial_store_registers(&p);
        let resume = partial_resume_registers(&p);
        let load = partial_load_registers(&p);
        let mut frg = [0u8; FRAGMENT_DESCRIPTOR_SIZE];
        let objects = RenderDescriptorObjects {
            record_a: 0x1000,
            shared: 0x2000,
            record_b: 0x3000,
            zero: 0x4000,
        };
        let metadata = RenderDescriptorMetadata {
            context_id: 1,
            submission_ordinal: 0,
            command_buffer_state_word: 0,
            ta_hardware_buffer_id: 0,
            submit_sequence: 0,
        };
        build_fragment_descriptor_base(
            &p,
            objects,
            metadata,
            G17pFragmentRegisters {
                main: &main,
                store: &store,
                resume: &resume,
                load: &load,
            },
            &mut frg,
        )
        .unwrap();
        assert_eq!(u16::from_le_bytes(frg[0x88..0x8a].try_into().unwrap()), 89);
        // Store-program header at +0xec8.
        let header = u32::from_le_bytes(frg[0xec8..0xecc].try_into().unwrap());
        assert_eq!(header, ((16 * 12) << 16) | 16);
    }

    #[test]
    fn invalid_dimensions_and_utiles_are_refused() {
        let mut p = triangle_params();
        p.width = 0;
        assert_eq!(
            build_ta_registers(&p),
            Err(RenderBuildError::ZeroDimensions)
        );
        let mut p = triangle_params();
        p.utile_width = 24;
        assert_eq!(
            build_ta_registers(&p),
            Err(RenderBuildError::UtileDimensions)
        );
        let mut p = triangle_params();
        p.tilemap = p.context_base - 1;
        assert_eq!(
            build_ta_registers(&p),
            Err(RenderBuildError::AddressBeforeContext)
        );
    }
}
