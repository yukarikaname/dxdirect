//! G17/G18 render descriptor encoder (the macOS triangle encode side).
//!
//! Provenance: adapted from the public asahi Linux M5 graphics backend
//! (aurora-silicon/linux @ `e50ba38b24140fc0751b811ea093c8f843bcec76`,
//! `drivers/gpu/drm/asahi/m5/`), whose files carry MIT or GPL-2.0-only-OR-MIT
//! licenses — used here under the MIT option, with attribution in
//! THIRD_PARTY.md. The encoder turns a [`G17pRenderParameters`] vector into
//! the firmware TA (tiler) and fragment (3D) descriptor pairs
//! (0x9c0 + 0x2240 bytes) that the G17/G18-generation command stream
//! consumes; the register lists are oracle-verified against captured native
//! TA/3D command records on the reference chip.
//!
//! Why this matters for dxdirect: the macOS 27 / G18G kext stall lives in
//! the G16-era render-pass record translation. G18 (M6) reports the same
//! HAL300 command stream as M5 (asahi uapi `gpu_hal_generation`), and this
//! encoder is the public, working encode side for that generation — the
//! missing piece between dxdirect's native submission path (TRAP0 replay,
//! proven compute + batching) and a rendered triangle.
//!
//! Module map:
//!   * [`desc`] — common resource lowering: parameter vector, the 73-write
//!     TA and 89-write fragment register programs, partial-store/resume/
//!     load programs, geometry, descriptor layout + address-encoding rules.
//!   * [`m5`] — the M5/G17G remap on top: 82-write TA / 90-write fragment
//!     programs, per-stage controls, USC submission state, PB descriptors.
//!   * [`profile`] — the verified 256x256 reference triangle (parameters +
//!     controls + descriptor overrides) and the firmware descriptor-graph
//!     layout constants.
//!
//! Status: pure encoder, offline-tested (golden register counts, descriptor
//! sizes/boundaries, profile pinning). Wiring it into the native submission
//! path (queue/ring publication of the descriptor graph on G18G) is the
//! next increment; G18 graphics-scratch deltas are first-run verification
//! targets.

pub mod author;
pub mod desc;
pub mod m5;
pub mod profile;
pub mod resource;

pub use desc::{
    FRAGMENT_DESCRIPTOR_SIZE, G17pFragmentRegisters, G17pRenderParameters, RegisterWrite,
    RenderBuildError, RenderDescriptorMetadata, RenderDescriptorObjects, TA_DESCRIPTOR_SIZE,
};
pub use m5::{M5RenderBuildError, M5RenderControls, M5RenderStageControls, M5RenderUscState};
pub use profile::triangle_parameters;
