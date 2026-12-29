//! Apple AGX chip family map: M1–M6 (G13–G18) identification, known IOKit
//! service names / variants, and per-generation capability gates.
//!
//! The AGX accelerator IOKit service name encodes the GPU generation and
//! variant, e.g. `AGXAcceleratorG18G` (M6), `AGXAcceleratorG17X` (M5 Max),
//! `AGXAcceleratorG14P` (M2 Pro), `AGXAcceleratorG13G_B0` (M1 stepping).
//! Board variants differ per SoC bin (`G`, `P`, `X`, `S`, `C`, or no
//! suffix on older kexts, plus an optional `_XY` revision), so discovery
//! cannot rely on a short hardcoded list: macOS-only code additionally
//! enumerates every `AGXAccelerator` subclass from the IORegistry and
//! parses the names here.
//!
//! What "support" means per generation is tracked explicitly in
//! [`AgxChip::capabilities`], not inferred from "the device opened":
//!
//! | family | generation | device open/probe | BO alloc (sel 0x09) | HAL300 render encoder | G18G capture replay |
//! |--------|-----------|-------------------|---------------------|-----------------------|---------------------|
//! | M1     | G13       | yes               | yes                 | no                    | no                  |
//! | M2     | G14       | yes               | yes                 | no                    | no                  |
//! | M3     | G15       | yes               | yes                 | no                    | no                  |
//! | M4     | G16       | yes               | yes                 | no                    | no                  |
//! | M5     | G17G/X    | yes               | yes                 | yes                   | no                  |
//! | —      | G17P      | yes               | yes                 | no (HAL200 runtime)   | no                  |
//! | M6     | G18       | yes               | yes                 | yes                   | yes (G18G)          |
//!
//! Evidence behind the columns:
//!   * **device open/probe** — the IOKit user-client protocol
//!     (client type 0x100005, GET_VERSION 456-byte blob, USC profile init)
//!     is shared across the family; the A5omics selector map found the
//!     "same user-facing ABI across the family" on G15/G16/G17/G17P, and
//!     dxdirect has hardware-validated it on G16 (macOS 26.6.2) and G18
//!     (macOS 27.3).
//!   * **BO alloc** — selector 0x09 ALLOCATE_MEM struct {in 0x68 / out
//!     0x58} validated on G16 and G18; same user ABI elsewhere.
//!   * **HAL300 render encoder** (`crate::render`) — adapted from the
//!     public asahi Linux M5/G17-G18 graphics backend; oracle-verified for
//!     G17/G18 (asahi UAPI: M5 T8142 and G18 report HAL300). Fail-closed on
//!     G13–G16 and on G17P (A18 Pro / MacBook Neo T8140), whose runtime
//!     reports HAL200 per the same UAPI header, so the HAL300 register
//!     programs are not guaranteed to match.
//!   * **G18G capture replay** (`crate::native`, `crate::native_batch`,
//!     `crate::render_session`, `crate::render_template`) — the captured
//!     streams contain G18G-only kext structs/opcodes; replaying them on a
//!     different generation is refused instead of submitting foreign bytes.
//!
//! G13–G16 command-stream authoring (HAL_LEGACY / HAL200) is the remaining
//! per-generation layer on top of this family map.

use std::fmt;

/// IOKit class prefix of every AGX accelerator service.
pub const AGX_SERVICE_PREFIX: &str = "AGXAccelerator";

/// Every AGX GPU generation dxdirect knows about, oldest first
/// (G13 = M1, G14 = M2, G15 = M3, G16 = M4, G17 = M5, G18 = M6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AgxGeneration {
    G13,
    G14,
    G15,
    G16,
    G17,
    G18,
}

impl AgxGeneration {
    /// All known generations, oldest first.
    pub const ALL: [AgxGeneration; 6] = [
        Self::G13,
        Self::G14,
        Self::G15,
        Self::G16,
        Self::G17,
        Self::G18,
    ];

    /// The two-digit generation number (`13`..=`18`).
    pub const fn number(self) -> u32 {
        match self {
            Self::G13 => 13,
            Self::G14 => 14,
            Self::G15 => 15,
            Self::G16 => 16,
            Self::G17 => 17,
            Self::G18 => 18,
        }
    }

    /// Parse the two-digit generation number.
    pub const fn from_number(n: u32) -> Option<Self> {
        match n {
            13 => Some(Self::G13),
            14 => Some(Self::G14),
            15 => Some(Self::G15),
            16 => Some(Self::G16),
            17 => Some(Self::G17),
            18 => Some(Self::G18),
            _ => None,
        }
    }

    /// Short generation tag as it appears in service names (`"G13"`..`"G18"`).
    pub const fn tag(self) -> &'static str {
        match self {
            Self::G13 => "G13",
            Self::G14 => "G14",
            Self::G15 => "G15",
            Self::G16 => "G16",
            Self::G17 => "G17",
            Self::G18 => "G18",
        }
    }

    /// Apple marketing family for this GPU generation (`G13` = M1 ...
    /// `G18` = M6). Pro/Max/Ultra bins share the base family's generation.
    pub const fn family(self) -> &'static str {
        match self {
            Self::G13 => "M1",
            Self::G14 => "M2",
            Self::G15 => "M3",
            Self::G16 => "M4",
            Self::G17 => "M5",
            Self::G18 => "M6",
        }
    }

    /// Unified shader core (USC) ISA generation, per the public asahi DRM
    /// UAPI (`backends/agx/refs/asahi_drm.h`): "2 for G13/G14 and 3 for
    /// G15". Newer generations stay on USC 3.
    pub const fn usc_generation(self) -> u32 {
        match self {
            Self::G13 | Self::G14 => 2,
            Self::G15 | Self::G16 | Self::G17 | Self::G18 => 3,
        }
    }
}

/// Which dxdirect command paths can run on a chip. Each flag is a hard
/// gate: an unsupported path returns an explicit error instead of
/// submitting bytes encoded for another generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgxCapabilities {
    /// IOKit device open/probe (UNK2/UNK0/UNK5/GET_VERSION/UNK100 + USC
    /// profile init).
    pub device_open: bool,
    /// BO allocation over selector 0x09 with the validated struct shapes.
    pub buffer_alloc: bool,
    /// HAL300 render descriptor encoder (`crate::render`, G17/G18).
    pub hal300_render: bool,
    /// Captured G18G stream replay (`native`, `native_batch`,
    /// `render_session`, `render_template`).
    pub g18g_capture_replay: bool,
}

/// A parsed AGX accelerator identity: `AGXAcceleratorG<gen><variant>[_<rev>]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AgxChip {
    /// GPU generation (G13..G18).
    pub generation: AgxGeneration,
    /// Variant letter after the generation digits (`G`, `P`, `X`, `S`,
    /// `C`, ...), or `None` for older/unlettered service names such as
    /// `AGXAcceleratorG14`.
    pub variant: Option<char>,
    /// Optional two-character stepping suffix after `_`, e.g. `('B', '0')`
    /// for `AGXAcceleratorG13G_B0`.
    pub revision: Option<(char, char)>,
}

impl AgxChip {
    /// Build a chip identity without a revision suffix.
    pub const fn new(generation: AgxGeneration, variant: Option<char>) -> Self {
        Self {
            generation,
            variant,
            revision: None,
        }
    }

    /// Parse an IOKit service name. Returns `None` when the name is not an
    /// `AGXAccelerator` service or its generation is unknown.
    pub fn parse_service_name(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(AGX_SERVICE_PREFIX)?;
        let rest = rest.strip_prefix('G')?;
        let bytes = rest.as_bytes();
        if bytes.len() < 2 || !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
            return None;
        }
        let generation = AgxGeneration::from_number(
            u32::from(bytes[0] - b'0') * 10 + u32::from(bytes[1] - b'0'),
        )?;
        let mut tail = &rest[2..];
        let mut variant = None;
        let mut revision = None;
        if let Some((letter, after)) = tail.split_at_checked(1) {
            let c = letter.chars().next()?;
            if c.is_ascii_uppercase() {
                variant = Some(c);
                tail = after;
            }
        }
        if !tail.is_empty() {
            let rev = tail.strip_prefix('_')?;
            let mut chars = rev.chars();
            let a = chars.next()?;
            let b = chars.next()?;
            if chars.next().is_some() || !a.is_ascii_uppercase() || !b.is_ascii_alphanumeric() {
                return None;
            }
            revision = Some((a, b));
        }
        Some(Self {
            generation,
            variant,
            revision,
        })
    }

    /// Canonical service name for this chip.
    pub fn service_name(&self) -> String {
        let mut out = format!("{AGX_SERVICE_PREFIX}{}", self.generation.tag());
        if let Some(v) = self.variant {
            out.push(v);
        }
        if let Some((a, b)) = self.revision {
            out.push('_');
            out.push(a);
            out.push(b);
        }
        out
    }

    /// Command paths dxdirect can run on this chip (see module docs).
    pub const fn capabilities(&self) -> AgxCapabilities {
        let g18 = matches!(self.generation, AgxGeneration::G18);
        // asahi UAPI: M5 (G17G/G17X) and G18 (M6) report HAL300; the G17P
        // runtime (A18 Pro / MacBook Neo) reports HAL200, so the HAL300
        // render programs are gated off for variant P.
        let hal300 = g18
            || (matches!(self.generation, AgxGeneration::G17)
                && !matches!(self.variant, Some('P')));
        AgxCapabilities {
            device_open: true,
            buffer_alloc: true,
            hal300_render: hal300,
            g18g_capture_replay: g18,
        }
    }
}

impl fmt::Display for AgxChip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.generation.family(), self.service_name())
    }
}

/// Known AGX accelerator service names, newest generation first. This is
/// the static probe list (useful where IORegistry enumeration is not
/// available); macOS discovery also enumerates every `AGXAccelerator`
/// subclass dynamically, which covers variants not listed here.
pub const KNOWN_SERVICE_NAMES: &[&str] = &[
    "AGXAcceleratorG18G",
    "AGXAcceleratorG17X",
    "AGXAcceleratorG17P",
    "AGXAcceleratorG17G",
    "AGXAcceleratorG17",
    "AGXAcceleratorG16G",
    "AGXAcceleratorG16S",
    "AGXAcceleratorG16",
    "AGXAcceleratorG15G",
    "AGXAcceleratorG15C",
    "AGXAcceleratorG15",
    "AGXAcceleratorG14X",
    "AGXAcceleratorG14P",
    "AGXAcceleratorG14G",
    "AGXAcceleratorG14",
    "AGXAcceleratorG13G_B0",
    "AGXAcceleratorG13G",
    "AGXAcceleratorG13S",
    "AGXAcceleratorG13C",
    "AGXAcceleratorG13",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_known_service_name() {
        for &name in KNOWN_SERVICE_NAMES {
            let chip =
                AgxChip::parse_service_name(name).unwrap_or_else(|| panic!("{name} must parse"));
            assert_eq!(chip.service_name(), name, "round-trip {name}");
        }
    }

    #[test]
    fn parses_variant_variants() {
        let g18 = AgxChip::parse_service_name("AGXAcceleratorG18G").unwrap();
        assert_eq!(g18.generation, AgxGeneration::G18);
        assert_eq!(g18.variant, Some('G'));
        assert_eq!(g18.revision, None);

        let g14 = AgxChip::parse_service_name("AGXAcceleratorG14").unwrap();
        assert_eq!(g14.generation, AgxGeneration::G14);
        assert_eq!(g14.variant, None);

        let g13b0 = AgxChip::parse_service_name("AGXAcceleratorG13G_B0").unwrap();
        assert_eq!(g13b0.generation, AgxGeneration::G13);
        assert_eq!(g13b0.variant, Some('G'));
        assert_eq!(g13b0.revision, Some(('B', '0')));

        let g14p = AgxChip::parse_service_name("AGXAcceleratorG14P_A0").unwrap();
        assert_eq!(g14p.generation, AgxGeneration::G14);
        assert_eq!(g14p.variant, Some('P'));
        assert_eq!(g14p.revision, Some(('A', '0')));
    }

    #[test]
    fn rejects_foreign_and_unknown_names() {
        for bad in [
            "",
            "AGXAccelerator",
            "AGXAcceleratorG",
            "AGXAcceleratorG1",
            "AGXAcceleratorG12G",
            "AGXAcceleratorG19G",
            "AGXAcceleratorG18GG",
            "AGXAcceleratorG18G_",
            "AGXAcceleratorG18G_B",
            "AGXAcceleratorG18G_B00",
            "AGXAcceleratorG18_lower",
            "IOSurfaceRoot",
        ] {
            assert!(
                AgxChip::parse_service_name(bad).is_none(),
                "{bad:?} must not parse"
            );
        }
    }

    #[test]
    fn family_and_usc_map_covers_m1_through_m6() {
        let expected = [
            (AgxGeneration::G13, "M1", 2),
            (AgxGeneration::G14, "M2", 2),
            (AgxGeneration::G15, "M3", 3),
            (AgxGeneration::G16, "M4", 3),
            (AgxGeneration::G17, "M5", 3),
            (AgxGeneration::G18, "M6", 3),
        ];
        for (generation, family, usc) in expected {
            assert_eq!(generation.family(), family);
            assert_eq!(generation.usc_generation(), usc);
            assert_eq!(
                AgxGeneration::from_number(generation.number()),
                Some(generation)
            );
            assert_eq!(
                AgxGeneration::ALL[generation.number() as usize - 13],
                generation
            );
        }
    }

    #[test]
    fn capabilities_gate_per_generation() {
        for g in AgxGeneration::ALL {
            let chip = AgxChip::new(g, Some('G'));
            let c = chip.capabilities();
            assert!(c.device_open, "{g:?} device open");
            assert!(c.buffer_alloc, "{g:?} BO alloc");
            assert_eq!(
                c.hal300_render,
                matches!(g, AgxGeneration::G17 | AgxGeneration::G18),
                "{g:?} HAL300 render gate"
            );
            let g17p = AgxChip::new(g, Some('P')).capabilities();
            assert_eq!(
                g17p.hal300_render,
                matches!(g, AgxGeneration::G18),
                "{g:?} variant P HAL300 gate (G17P reports HAL200)"
            );
            assert_eq!(
                c.g18g_capture_replay,
                matches!(g, AgxGeneration::G18),
                "{g:?} capture gate"
            );
        }
    }

    #[test]
    fn known_names_are_ordered_newest_first() {
        let gens: Vec<u32> = KNOWN_SERVICE_NAMES
            .iter()
            .map(|n| {
                AgxChip::parse_service_name(n)
                    .expect("known name parses")
                    .generation
                    .number()
            })
            .collect();
        assert!(gens.windows(2).all(|w| w[0] >= w[1]), "{gens:?}");
        assert!(gens.contains(&13) && gens.contains(&18));
    }
}
