//! dxdirect-authored render-pass encoding (M2 first increment).
//!
//! M1 ([`crate::render_session`]) RENDERS by replaying a captured G18G
//! setup sequence. M2's encode side is dxdirect building its OWN render
//! passes: this module takes dxdirect-authored [`G17pRenderParameters`] +
//! stage controls and produces the TA (tiler) + fragment (3D) firmware
//! descriptor pair via the [`super::m5`] builders — the same oracle-verified
//! encoder the reference triangle uses, driven by dxdirect's parameters
//! instead of a capture.
//!
//! This is the foundation for an authorable graphics pipeline: resource
//! management (allocating the tilemap/TPC/attachment VAs the parameters
//! reference), shader authoring, and multi-draw state are the remaining M2
//! layers on top. Pure + offline (no GPU); the descriptors are byte-struct
//! verified here and rendered on G18G by the submission layer when wired.

use super::desc::{
    FRAGMENT_DESCRIPTOR_SIZE, G17pRenderParameters, RenderDescriptorMetadata,
    RenderDescriptorObjects, TA_DESCRIPTOR_SIZE,
};
use super::m5::{
    M5RenderBuildError, M5RenderControls, build_fragment_descriptor_base, build_ta_descriptor_base,
};

/// A dxdirect-authored render pass: the TA + fragment firmware descriptor
/// pair, sized to the G17/G18 firmware command layout.
#[derive(Debug, Clone)]
pub struct AuthoredRenderPass {
    ta: Vec<u8>,
    fragment: Vec<u8>,
}

impl AuthoredRenderPass {
    /// The TA (tiling) descriptor (`TA_DESCRIPTOR_SIZE` bytes).
    pub fn ta(&self) -> &[u8] {
        &self.ta
    }
    /// The fragment (3D) descriptor (`FRAGMENT_DESCRIPTOR_SIZE` bytes).
    pub fn fragment(&self) -> &[u8] {
        &self.fragment
    }
}

/// Author a render pass from dxdirect's own render parameters.
///
/// `objects` are the four descriptor-graph object addresses, `metadata` the
/// per-submission descriptor metadata, and `low_alias` the compact GART
/// alias base the firmware command pointers use. The fragment descriptor
/// carries `submit_sequence` 0 (the TA carries the submission's sequence).
pub fn author_render_pass(
    p: &G17pRenderParameters,
    controls: &M5RenderControls,
    objects: RenderDescriptorObjects,
    metadata: RenderDescriptorMetadata,
    low_alias: u64,
) -> Result<AuthoredRenderPass, M5RenderBuildError> {
    let mut ta = vec![0u8; TA_DESCRIPTOR_SIZE];
    build_ta_descriptor_base(p, controls, objects, metadata, low_alias, &mut ta)?;
    let mut fragment = vec![0u8; FRAGMENT_DESCRIPTOR_SIZE];
    let frag_meta = RenderDescriptorMetadata {
        submit_sequence: 0,
        ..metadata
    };
    build_fragment_descriptor_base(p, controls, objects, frag_meta, low_alias, &mut fragment)?;
    Ok(AuthoredRenderPass { ta, fragment })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::profile::triangle_parameters;

    fn objects() -> RenderDescriptorObjects {
        RenderDescriptorObjects {
            record_a: 0xffff_fc20_c100_8000,
            shared: 0xffff_fc20_c100_c000,
            record_b: 0xffff_fc20_c101_0000,
            zero: 0xffff_fc20_c101_4000,
        }
    }

    fn metadata() -> RenderDescriptorMetadata {
        RenderDescriptorMetadata {
            context_id: 1,
            submission_ordinal: 0,
            command_buffer_state_word: 0,
            ta_hardware_buffer_id: 0,
            submit_sequence: 1,
        }
    }

    /// dxdirect authors its OWN render pass at 512x512 — a geometry the
    /// captured 256x256 triangle never used — and the encoder produces
    /// structurally valid descriptors. The M2 encode-side foundation.
    #[test]
    fn authored_render_pass_is_structurally_valid() {
        let (mut p, controls) = triangle_parameters();
        p.width = 512;
        p.height = 512;
        let pass = author_render_pass(&p, &controls, objects(), metadata(), 0x70_0030_0000)
            .expect("author render pass");

        assert_eq!(pass.ta().len(), TA_DESCRIPTOR_SIZE);
        assert_eq!(pass.fragment().len(), FRAGMENT_DESCRIPTOR_SIZE);

        // TA RCE boundaries reflect the 82-write M5 TA program.
        assert_eq!(
            u16::from_le_bytes(pass.ta()[0x3a..0x3c].try_into().unwrap()),
            82
        );
        // TA register-program header at +0x768: (bytes << 16) | count.
        let ta_header = u32::from_le_bytes(pass.ta()[0x768..0x76c].try_into().unwrap());
        assert_eq!(ta_header & 0xffff, 82);
        // Fragment register-program header at +0x7a8: count = 90 (M5).
        let frg_header = u32::from_le_bytes(pass.fragment()[0x7a8..0x7ac].try_into().unwrap());
        assert_eq!(frg_header & 0xffff, 90);
    }

    /// The authored geometry actually changes the descriptors: the 512x512
    /// pass differs from the captured 256x256 profile in the geometry-
    /// derived fields, proving dxdirect's parameters drive the encoding.
    #[test]
    fn authored_geometry_differs_from_captured() {
        let (p256, controls) = triangle_parameters();
        let mut p512 = p256;
        p512.width = 512;
        p512.height = 512;
        let a = author_render_pass(&p256, &controls, objects(), metadata(), 0x70_0030_0000)
            .expect("256 pass");
        let b = author_render_pass(&p512, &controls, objects(), metadata(), 0x70_0030_0000)
            .expect("512 pass");
        assert_ne!(
            a.ta(),
            b.ta(),
            "512x512 TA descriptor must differ from 256x256"
        );
        assert_ne!(
            a.fragment(),
            b.fragment(),
            "512x512 fragment descriptor must differ from 256x256"
        );
    }
}
