// Constants adapted from asahi Linux `drivers/gpu/drm/asahi/m5/resources/
// graphics_job.rs` (aurora-silicon/linux @
// e50ba38b24140fc0751b811ea093c8f843bcec76), SPDX-License-Identifier:
// GPL-2.0-only OR MIT — used under the MIT option. See THIRD_PARTY.md.

//! The reference triangle profile and the M5 graphics-job graph layout.
//!
//! `triangle_parameters` is the fixed 256x256 single-layer reference
//! configuration the public M5 backend uses for its bounded native-program
//! render (25G76 firmware, J813/G17G): the parameter vector + stage
//! controls that produced the verified native draws. The graph constants
//! describe the firmware-visible descriptor graph the same backend maps
//! (kernel window `HIGH`, compact GART alias `LOW`, stage slots, parameter
//! manager, USC pools, signals, timestamps).
//!
//! dxdirect targets macOS G18G (M6), which reports the same HAL300 command
//! stream as M5 (asahi uapi: "M5 (T8142) and G18 (M6) report
//! DRM_ASAHI_GPU_HAL_300"). G18 adds the graphics-scratch feature
//! (`drm_asahi_g18_render_resources`); the deltas are recorded in
//! `docs/ROADMAP.md` and are first-run verification targets, not guessed
//! values.

use super::{desc::G17pRenderParameters, m5::M5RenderControls, m5::M5RenderStageControls};

// ---------------------------------------------------------------------------
// Firmware descriptor graph layout (graphics_job.rs constants)
// ---------------------------------------------------------------------------

/// Kernel firmware window base (the descriptors, PM and USC state live
/// here, uncached for firmware).
pub const GRAPH_HIGH: u64 = 0xffff_fc20_c100_0000;
/// Compact GART alias of the same graph (2^36 window), what the firmware
/// command pointers consume.
pub const GRAPH_LOW: u64 = 0x70_0030_0000;
/// Total graph size.
pub const GRAPH_BYTES: usize = 0x40000;

/// TA descriptor slot offset (0x9c0 bytes).
pub const SLOT_TA: usize = 0;
/// Fragment descriptor slot offset (0x2240 bytes).
pub const SLOT_FRAGMENT: usize = 0x4000;
/// Scheduler record offset (0xc8 bytes, firmware cleans after unlink).
pub const SLOT_SCHEDULER: usize = 0x8000;
/// Signals window base (separate uncached mapping).
pub const SIGNALS_HIGH: u64 = GRAPH_HIGH + 0x80000;
/// Submitted-count word inside the signals window.
pub const SIGNAL_SUBMITTED: usize = 0;
/// Parameter-manager state offsets.
pub const SLOT_PM: usize = 0xc000;
pub const SLOT_PM_SHARED: usize = 0x10000;
pub const SLOT_PM_COUNTER: usize = 0x14000;
pub const SLOT_PM_BLOCKS: usize = 0x18000;
/// USC private-memory pool offsets.
pub const SLOT_USC: usize = 0x1c000;
pub const SLOT_USC_INNER: usize = 0x20000;
pub const SLOT_USC_STATISTICS: usize = 0x24000;
/// Scene-state slots (80 x 0x80; scene 1 at +0x80 is the job's scene).
pub const SLOT_SCENES: usize = 0x30000;
pub const SLOT_SCENE_ZERO: usize = SLOT_SCENES + 80 * 0x80;
pub const SLOT_SCENE_ONE: usize = SLOT_SCENES + 0x80;
/// Timestamp slots.
pub const SLOT_TIMESTAMPS: usize = 0x38000;
pub const STAMPS_A: usize = 0x4000;
pub const STAMPS_B: usize = 0x8000;
/// PB page-list / metrics firmware aliases.
pub const PAGE_LIST_HIGH: u64 = GRAPH_HIGH + 0x40000;
pub const METRICS_HIGH: u64 = GRAPH_HIGH + 0x60000;
/// Architectural user/GART base (2^36).
pub const USER_BASE: u64 = 0x10_0000_0000;
/// Parameter-buffer hardware ID of the reference job.
pub const PB_HARDWARE_ID: u32 = 0;
/// USC FList hardware ID of the reference job (graphics_usc::HARDWARE_ID).
pub const USC_HARDWARE_ID: u32 = 1;
/// The reference job's two queue IDs.
pub const QUEUE_IDS: [u8; 2] = [10, 11];

// ---------------------------------------------------------------------------
// The fixed 256x256 reference triangle
// ---------------------------------------------------------------------------

/// The reference triangle parameter vector + stage controls (verbatim from
/// the public M5 backend's `triangle_parameters`, with the resource-graph
/// fields the caller owns left at their reference values).
pub fn triangle_parameters() -> (G17pRenderParameters, M5RenderControls) {
    let mut p = G17pRenderParameters::source_rsrc8();
    p.aux_fb = 0x10000288000;
    p.aux_fb_flags = 0x10c001;
    p.aux_fb_page_count = 0x100000;
    p.context_base = USER_BASE;
    p.cycle = 0x220040;
    p.deflake_1 = 0x1000068340;
    p.deflake_2 = 0x1000068040;
    p.deflake_3 = 0x1000068000;
    p.depth_aux_buffer = 0;
    p.depth_aux_stride = 0;
    p.depth_buffer = 0;
    p.depth_clear_value_bits = 0x3f800000;
    p.depth_dimensions = 0;
    p.depth_flags = 0;
    p.depth_stride = 0;
    p.encoder = 0x1000018000;
    p.fragment_lifecycle = 0x4089f4c0508e74c;
    p.fragment_status = 0x1000258000;
    p.heapmeta = 0x1000261000;
    p.width = 256;
    p.height = 256;
    p.layers = 1;
    p.lifecycle = 0x4089f4c0508e74d;
    p.load_pipeline = 0x10000170200;
    p.load_pipeline_bind = 0xffff800000000040;
    p.merge_upper_x_bits = 0x3bddb3d9;
    p.merge_upper_y_bits = 0x3bddb3d9;
    p.multisample_control = 0x88;
    p.occlusion_query_base = 0;
    p.ppp_control = 0x202;
    p.record_index = 0x80041;
    p.stencil_aux_buffer = 0;
    p.stencil_aux_stride = 0;
    p.stencil_buffer = 0;
    p.stencil_clear_value = 0;
    p.stencil_stride = 0;
    p.store_pipeline = 0x10000170400;
    p.store_pipeline_bind = 0;
    p.ta_hardware_buffer_id = PB_HARDWARE_ID;
    p.ta_status = 0x1000078000;
    p.tib_blocks = 0;
    p.tile_config = 0x10280;
    p.tilemap = 0x1000260000;
    p.tpc = 0x1000288000;
    p.usc_flist_hardware_buffer_id = USC_HARDWARE_ID;
    p.utile_config = 0xa000;
    p.utile_height = 32;
    p.utile_width = 32;
    p.absolute_pointers = false;
    p.partial_store_pipeline_bind = 0;
    p.partial_store_pipeline = 0x10000170400;
    p.partial_load_pipeline_bind = 0xffff800000000040;
    p.partial_load_pipeline = 0x10000170000;
    p.depth_bias_array = 0x100002d8000;
    p.scissor_array = 0x10000180000;
    p.ta_timestamp_start = GRAPH_HIGH + SLOT_TIMESTAMPS as u64;
    p.ta_timestamp_end = p.ta_timestamp_start + 8;
    p.fragment_timestamp_start = p.ta_timestamp_start;
    p.fragment_timestamp_end = p.ta_timestamp_end;
    let controls = M5RenderControls {
        ta: M5RenderStageControls {
            resource_flags: 0x4054b,
            resource_control: 0x200000001,
            ptc_max: 0xc6,
            work_key: 0x300,
        },
        fragment: M5RenderStageControls {
            resource_flags: 0x104054b,
            resource_control: 0x200000001,
            ptc_max: 0xce,
            work_key: 0x300,
        },
        ta_tile_control: 0x10c08860,
        ta_dispatch_control: 0x700,
        fragment_raster_control: 0x200000ff0200,
        fragment_tile_flags: 0x200003717f,
        store_pipeline_2_bind: 0,
        store_pipeline_2: 0x10000170400,
        partial_store_pipeline_2_bind: 0,
        partial_store_pipeline_2: 0x10000170400,
        partial_tile_flags: 0x200000,
    };
    (p, controls)
}

/// The fixed 256x256 reference overrides the public M5 backend applies to
/// the built descriptors ("independently observed in the successful 25G76
/// draw; these replace inherited Neo values"). Queue/stamp fields depend
/// on the submission mechanism and are deliberately NOT included; they are
/// listed here as documentation of the reference job:
///
///   TA: +0x79c = QUEUE_IDS[1], +0x7a0 = 0x100 (event stamp),
///       +0x7a8 = generation, 0x7b0/0x7b1 = 1,
///       +0x8a6/+0x8ae = SIGNALS_HIGH + STAMPS_A/B + QUEUE_IDS[0]*4,
///       +0x8b6 = 0x100, +0x8ba = QUEUE_IDS[0], +0x8c6 = (1<<40)|1
///   FRG: +0x2140/+0x2148 = SIGNALS_HIGH + STAMPS_A/B + QUEUE_IDS[1]*4,
///       +0x2150 = 0x100, +0x2154 = QUEUE_IDS[1], +0x215c = 0,
///       +0x2160 = (1<<40)|1
///
/// The pure-descriptor overrides (below) apply to every 256x256 render.
pub fn apply_reference_descriptor_overrides(ta: &mut [u8], fragment: &mut [u8]) {
    use super::desc::put_u32;
    // TA: single-source reference controls.
    ta[0x789] = 8;
    ta[0x85f] = 7;
    put_u32(ta, 0x892, 0);
    ta[0x932] = 0;
    // Fragment: sample count + mode bytes.
    put_u32(fragment, 0x1fb0, 8);
    fragment[0x21cc] = 0;
    fragment[0x222d] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangle_profile_is_pinned() {
        let (p, controls) = triangle_parameters();
        assert_eq!((p.width, p.height, p.layers), (256, 256, 1));
        assert_eq!((p.utile_width, p.utile_height), (32, 32));
        assert_eq!(p.context_base, USER_BASE);
        assert_eq!(p.load_pipeline, 0x10000170200);
        assert_eq!(p.store_pipeline, 0x10000170400);
        assert_eq!(p.partial_load_pipeline, 0x10000170000);
        assert_eq!(p.tilemap, 0x1000260000);
        assert_eq!(p.tpc, 0x1000288000);
        assert_eq!(p.heapmeta, 0x1000261000);
        assert_eq!(p.record_index, 0x80041);
        assert_eq!(p.cycle, 0x220040);
        assert_eq!(p.ta_hardware_buffer_id, PB_HARDWARE_ID);
        assert_eq!(p.usc_flist_hardware_buffer_id, USC_HARDWARE_ID);
        assert_eq!(controls.ta.ptc_max, 0xc6);
        assert_eq!(controls.fragment.ptc_max, 0xce);
        assert_eq!(controls.ta_dispatch_control, 0x700);
        assert_eq!(controls.fragment_tile_flags, 0x200003717f);
    }

    #[test]
    fn graph_layout_is_pinned() {
        assert_eq!(GRAPH_HIGH, 0xffff_fc20_c100_0000);
        assert_eq!(GRAPH_LOW, 0x70_0030_0000);
        assert_eq!(GRAPH_BYTES, 0x40000);
        assert_eq!(SLOT_FRAGMENT, 0x4000);
        assert!(SLOT_FRAGMENT + super::super::desc::FRAGMENT_DESCRIPTOR_SIZE <= SLOT_SCHEDULER);
        assert_eq!(SIGNALS_HIGH, GRAPH_HIGH + 0x80000);
        assert_eq!(USER_BASE, 1 << 36);
    }

    #[test]
    fn reference_overrides_apply() {
        let mut ta = [0u8; super::super::desc::TA_DESCRIPTOR_SIZE];
        let mut frg = [0u8; super::super::desc::FRAGMENT_DESCRIPTOR_SIZE];
        apply_reference_descriptor_overrides(&mut ta, &mut frg);
        assert_eq!(ta[0x789], 8);
        assert_eq!(ta[0x85f], 7);
        assert_eq!(u32::from_le_bytes(ta[0x892..0x896].try_into().unwrap()), 0);
        assert_eq!(ta[0x932], 0);
        assert_eq!(
            u32::from_le_bytes(frg[0x1fb0..0x1fb4].try_into().unwrap()),
            8
        );
        assert_eq!(frg[0x21cc], 0);
        assert_eq!(frg[0x222d], 0);
    }
}
