//! G18G render command-stream word framing — the decodable lead + the wall.
//!
//! M2 empirical RE of the render draw stream (`refs/tri_m6.cap`
//! `0x104dcc000`) established (NOTES-macos27-G18.md):
//!   * the stream shares the compute `11`/`09` opcode family,
//!   * it is organised in ~0x240 (576 B) stride command UNITS (phases),
//!   * the word inventory is the shared backbone `11 01/03/05/07` + `09 21`
//!     plus VDM-specific `11 25/31/37` and `09 25/31/37/39/45/47/53/55/61`.
//!
//! This module pins the one rigorously decodable part: the LEADING command
//! words use a fixed 6-byte framing `[opcode:u8][subword:u8][param:u32 LE]`
//! (the same shape as the compute `11 05`+param word). [`decode_leading_words`]
//! decodes them while the opcode stays in `{0x11, 0x09}`; [`RenderWord::emit`]
//! re-emits them, and the round-trip test proves byte-identity against the
//! capture for that lead.
//!
//! THE WALL (documented, not guessed): beyond the lead, the framing is
//! VARIABLE-LENGTH — at `0x104dcc000 + 0x12` the next byte is `0x41`, not an
//! `11`/`09` opcode, and only ~7% of 6-byte-aligned positions across the
//! stream carry a valid opcode. So a byte-exact decode of the full render
//! stream needs each command's parameter length — part of the Apple-proprietary
//! G18 grammar that is in no public source (NOTES: "the macOS G18 `11/09` app
//! render grammar is in NO public source"). This module therefore emits and
//! round-trips the DECODABLE LEAD only; it does not claim the full stream.
//! Turning the lead + word inventory into a verified, emittable full render
//! draw sequence is gated on that grammar or a (deferred, risky) GPU probe.

/// One command word: opcode, subword, and its u32 parameter (little-endian
/// on the wire). The 6-byte framing holds for the leading words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderWord {
    pub opcode: u8,
    pub subword: u8,
    pub param: u32,
}

/// Bytes per 6-byte-framed command word.
pub const WORD_SIZE: usize = 6;

/// The valid command opcodes in the `11`/`09` family.
pub const OPCODES: [u8; 2] = [0x11, 0x09];

impl RenderWord {
    /// Emit this word in the 6-byte framing.
    pub fn emit(self) -> [u8; WORD_SIZE] {
        let mut out = [0u8; WORD_SIZE];
        out[0] = self.opcode;
        out[1] = self.subword;
        out[2..6].copy_from_slice(&self.param.to_le_bytes());
        out
    }

    /// Parse one 6-byte-framed word.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < WORD_SIZE {
            return None;
        }
        Some(Self {
            opcode: bytes[0],
            subword: bytes[1],
            param: u32::from_le_bytes(bytes[2..6].try_into().unwrap()),
        })
    }

    /// True when this word's opcode is in the `11`/`09` family.
    pub fn is_family(&self) -> bool {
        OPCODES.contains(&self.opcode)
    }
}

/// The shared CDM+VDM backbone subwords (common state setup), from the word
/// inventory. TENTATIVE map — see NOTES; not per-word verified.
pub const BACKBONE: [(u8, u8); 5] = [
    (0x11, 0x01),
    (0x11, 0x03),
    (0x11, 0x05),
    (0x11, 0x07),
    (0x09, 0x21),
];

/// The VDM-specific render subwords (state/draw), from the word inventory.
/// TENTATIVE map — see NOTES.
pub const VDM_SUBWORDS: [(u8, u8); 12] = [
    (0x11, 0x25),
    (0x11, 0x31),
    (0x11, 0x37),
    (0x09, 0x25),
    (0x09, 0x31),
    (0x09, 0x37),
    (0x09, 0x39),
    (0x09, 0x45),
    (0x09, 0x47),
    (0x09, 0x53),
    (0x09, 0x55),
    (0x09, 0x61),
];

/// The ~0x240 (576 B) command-unit (phase) stride.
pub const UNIT_STRIDE: usize = 0x240;

/// Decode the leading 6-byte-framed command words while the opcode stays in
/// the `11`/`09` family. Stops at the first non-family byte (the framing
/// wall) or the end of `bytes`. This is the rigorously decodable lead; the
/// rest of the stream is variable-length-framed (grammar-gated).
pub fn decode_leading_words(bytes: &[u8]) -> Vec<RenderWord> {
    let mut words = Vec::new();
    let mut off = 0;
    while off + WORD_SIZE <= bytes.len() {
        let w = RenderWord::parse(&bytes[off..]).unwrap();
        if !w.is_family() {
            break;
        }
        words.push(w);
        off += WORD_SIZE;
    }
    words
}

/// Emit a word sequence in the 6-byte framing.
pub fn emit_words(words: &[RenderWord]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * WORD_SIZE);
    for w in words {
        out.extend_from_slice(&w.emit());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::CapEvent;

    fn render_stream_b() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        );
        let raw = std::fs::read(path).expect("read tri_m6.cap");
        let events = crate::cap::parse(&raw).expect("parse capture");
        events
            .iter()
            .find_map(|e| match e {
                CapEvent::Memory(m) if m.address == 0x104dcc000 => Some(m.data.clone()),
                _ => None,
            })
            .expect("render stream region 0x104dcc000")
    }

    /// The lead decodes to the inventory's leading words: `11 05`, `11 07`,
    /// `11 25` (the VDM-specific word), then the framing wall.
    #[test]
    fn leading_words_decode_to_inventory() {
        let stream = render_stream_b();
        let words = decode_leading_words(&stream);
        assert!(words.len() >= 3, "expected at least the 3 lead words");
        assert_eq!((words[0].opcode, words[0].subword), (0x11, 0x05));
        assert_eq!((words[1].opcode, words[1].subword), (0x11, 0x07));
        assert_eq!((words[2].opcode, words[2].subword), (0x11, 0x25));
        // All lead words are family opcodes.
        assert!(words.iter().all(|w| w.is_family()));
    }

    /// Round-trip: re-emitting the decoded lead is byte-identical to the
    /// capture's lead (the rigorously decodable part).
    #[test]
    fn lead_round_trips_byte_identical() {
        let stream = render_stream_b();
        let words = decode_leading_words(&stream);
        let reemitted = emit_words(&words);
        assert_eq!(
            reemitted,
            &stream[..reemitted.len()],
            "decoded lead must re-emit byte-identical to the capture"
        );
    }

    /// The framing wall is real: right after the lead, the next byte is NOT
    /// a family opcode (variable-length framing begins).
    #[test]
    fn framing_wall_after_lead() {
        let stream = render_stream_b();
        let words = decode_leading_words(&stream);
        let wall_off = words.len() * WORD_SIZE;
        assert!(wall_off < stream.len(), "stream extends past the lead");
        let next_op = stream[wall_off];
        assert!(
            !OPCODES.contains(&next_op),
            "byte after the lead (0x{next_op:02x}) must not be a family opcode — the framing wall"
        );
    }

    /// The word inventory constants match the RE'd stream families.
    #[test]
    fn inventory_constants_are_family_words() {
        for &(op, _sub) in BACKBONE.iter().chain(VDM_SUBWORDS.iter()) {
            assert!(
                OPCODES.contains(&op),
                "inventory opcode 0x{op:02x} must be 11/09"
            );
        }
        assert_eq!(UNIT_STRIDE, 576);
    }
}
