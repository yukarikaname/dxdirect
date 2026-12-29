//! Render-resource management — the M2 next-layer foundation.
//!
//! An authored render pass references GPU resources by VA: the color render
//! target, the tiler metadata (tilemap / heap metadata / TPC) and the
//! framebuffer aux (tilebuffer spill). [`RenderResourcePlan`] models WHAT an
//! authored pass needs to allocate and [`RenderResourcePlan::apply`] maps it
//! onto the encoder's [`G17pRenderParameters`] — the bridge from dxdirect's
//! own GPU allocations to the `render/` encoder.
//!
//! This is the offline data model. The GPU layer (next step) supplies real
//! VAs from dxdirect's GPU-VA allocator and binds the allocations; here the
//! plan's VAs are declared, which is enough to prove the parameter mapping
//! and the authored-descriptor structure end to end.

use super::desc::G17pRenderParameters;

/// A dxdirect color render target for an authored pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderTarget {
    pub gpu_va: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes per pixel of the rendered color format (4 for RGBA8/BGRA8).
    pub bytes_per_pixel: u32,
}

/// The tiler metadata regions an authored pass needs. `tpc_size` is the
/// geometry size of the owned TPC subregion (before capacity page rounding).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TilerResources {
    pub tilemap: u64,
    pub heapmeta: u64,
    pub tpc: u64,
    pub tpc_size: u64,
}

/// A complete resource plan for one authored render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderResourcePlan {
    pub target: RenderTarget,
    pub tiler: TilerResources,
    /// Framebuffer aux (tilebuffer spill) VA.
    pub aux_fb: u64,
}

impl RenderResourcePlan {
    /// Fill a base parameter set's geometry + resource VAs from this plan.
    ///
    /// Single-layer only (layers stays as the base set): `layermeta` aliases
    /// `heapmeta`, matching the encoder's M5 path which addresses heap
    /// metadata directly. The plan does NOT touch stage controls, pipeline
    /// bindings or attachment formats — those come from the base parameter
    /// set / controls the caller supplies.
    pub fn apply(self, p: &mut G17pRenderParameters) {
        p.width = self.target.width;
        p.height = self.target.height;
        p.tilemap = self.tiler.tilemap;
        p.heapmeta = self.tiler.heapmeta;
        p.layermeta = self.tiler.heapmeta;
        p.tpc = self.tiler.tpc;
        p.tpc_size = self.tiler.tpc_size;
        p.aux_fb = self.aux_fb;
    }

    /// The render-target stride implied by the plan (bytes per row).
    pub fn target_stride(&self) -> u64 {
        u64::from(self.target.width) * u64::from(self.target.bytes_per_pixel)
    }
}

/// A dxdirect-authored plan laid out from a base GPU VA (the window
/// dxdirect's allocator hands the pass). The tiler metadata and aux live at
/// fixed offsets above the target so the layout is reproducible; real
/// allocations substitute real VAs at authoring time.
pub fn dxdirect_plan(
    base_va: u64,
    width: u32,
    height: u32,
    bytes_per_pixel: u32,
) -> RenderResourcePlan {
    RenderResourcePlan {
        target: RenderTarget {
            gpu_va: base_va,
            width,
            height,
            bytes_per_pixel,
        },
        tiler: TilerResources {
            tilemap: base_va + 0x1000,
            heapmeta: base_va + 0x2000,
            tpc: base_va + 0x3000,
            tpc_size: 0x800,
        },
        aux_fb: base_va + 0x4000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::author::author_render_pass;
    use crate::render::desc::{
        FRAGMENT_DESCRIPTOR_SIZE, RenderDescriptorMetadata, RenderDescriptorObjects,
        TA_DESCRIPTOR_SIZE,
    };
    use crate::render::profile::triangle_parameters;

    #[test]
    fn plan_apply_sets_geometry_and_resource_vas() {
        let (mut p, _controls) = triangle_parameters();
        let plan = dxdirect_plan(0x10_0000_0000, 512, 384, 4);
        plan.apply(&mut p);
        assert_eq!((p.width, p.height), (512, 384));
        assert_eq!(p.tilemap, 0x10_0000_1000);
        assert_eq!(p.heapmeta, 0x10_0000_2000);
        assert_eq!(p.layermeta, p.heapmeta, "single-layer aliases layermeta");
        assert_eq!(p.tpc, 0x10_0000_3000);
        assert_eq!(p.aux_fb, 0x10_0000_4000);
        assert_eq!(plan.target_stride(), 512 * 4);
    }

    #[test]
    fn planned_pass_authors_valid_descriptors() {
        let (mut p, controls) = triangle_parameters();
        // A dxdirect plan in the user window (>= 2^36) so the encoder's
        // compact-GART offset encoding is in range.
        let plan = dxdirect_plan(0x10_0000_0000, 512, 512, 4);
        plan.apply(&mut p);
        let pass = author_render_pass(
            &p,
            &controls,
            RenderDescriptorObjects {
                record_a: 0xffff_fc20_c100_8000,
                shared: 0xffff_fc20_c100_c000,
                record_b: 0xffff_fc20_c101_0000,
                zero: 0xffff_fc20_c101_4000,
            },
            RenderDescriptorMetadata {
                context_id: 1,
                submission_ordinal: 0,
                command_buffer_state_word: 0,
                ta_hardware_buffer_id: 0,
                submit_sequence: 1,
            },
            0x70_0030_0000,
        )
        .expect("author planned pass");
        assert_eq!(pass.ta().len(), TA_DESCRIPTOR_SIZE);
        assert_eq!(pass.fragment().len(), FRAGMENT_DESCRIPTOR_SIZE);
        // The planned 512x512 geometry drives the descriptors (differs from
        // the captured 256x256 base).
        let (base256, _c) = triangle_parameters();
        let captured = author_render_pass(
            &base256,
            &controls,
            RenderDescriptorObjects {
                record_a: 0xffff_fc20_c100_8000,
                shared: 0xffff_fc20_c100_c000,
                record_b: 0xffff_fc20_c101_0000,
                zero: 0xffff_fc20_c101_4000,
            },
            RenderDescriptorMetadata {
                context_id: 1,
                submission_ordinal: 0,
                command_buffer_state_word: 0,
                ta_hardware_buffer_id: 0,
                submit_sequence: 1,
            },
            0x70_0030_0000,
        )
        .expect("author captured pass");
        assert_ne!(
            pass.ta(),
            captured.ta(),
            "planned geometry must change the TA descriptor"
        );
    }
}
