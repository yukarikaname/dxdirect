//! G18G render command-stream word framing — the decodable lead + the wall.
//!
//! M2 empirical RE of the render draw stream (`refs/tri_m6.cap`
//! `0x104dcc000`) established (NOTES-macos27-G18.md):
//!   * the stream shares the compute `11`/`09` opcode family,
//!   * it is organised in ~0x240 (576 B) stride command UNITS (phases),
//!   * the word inventory is the shared backbone `11 01/03/05/07` + `09 21`
//!     plus VDM-specific `11 25/31/37` and `09 25/31/37/39/45/47/53/55/61`.
//!
//! This module pins the rigorously decodable parts. The LEADING command
//! words use a fixed 6-byte framing `[opcode:u8][subword:u8][param:u32 LE]`
//! (the same shape as the compute `11 05`+param word); [`decode_leading_words`]
//! decodes them while the opcode stays in `{0x11, 0x09}`; [`RenderWord::emit`]
//! re-emits them, and round-trip tests prove byte-identity against the
//! capture for that lead.
//!
//! THE WALL — DECOMPOSED (second RE pass): beyond the 3-word family lead the
//! stream is NOT random. The byte at +0x12 is `0x41` — a CONSTANT fourth
//! header word ([`HEADER4_OPCODE`]) present in every observed lead — and the
//! region past it is a dense STATE-WRITE CLUSTER that decomposes into:
//!   (a) a per-unit header with two arithmetic rules ([`unit_param1`],
//!       [`WORD2_PARAM`]);
//!   (b) phase PREAMBLES around state handles `0x302080XX` (partially
//!       characterized; they vary per phase);
//!   (c) a CORE CHAIN of 8 state-write commands whose sub/trail fields are
//!       arithmetic chains — [`emit_core_chain`] reproduces all three
//!       captured cores byte-identically (tested).
//! What remains gated on the proprietary G18 grammar (in no public source;
//! see NOTES) is the SEMANTICS of handle/sub/trail, the preamble generation
//! rule, and the post-chain unit body — not the stream's SHAPE. The shape is
//! now emittable; a renderable draw still needs semantic verification (GPU
//! probes deferred by the wedge protocol).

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
/// the `11`/`09` family. Stops at the first non-family byte (the header's
/// constant `0x41` fourth word) or the end of `bytes`. This is the
/// rigorously decodable lead; the rest of the stream is framed by the
/// header/state-chain model below.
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

// ---------------------------------------------------------------------------
// Header model — verified across every observed lead (long u0/u1/u2 + short).
// ---------------------------------------------------------------------------

/// Opcode of the 4th stream word. Every observed lead is a four-word header
/// `[11 05 P1][11 07 P2][11 S Q][41 T ...]`; the 4th word's opcode is
/// `0x41` — constant across all leads, and outside the `11`/`09` family
/// (which is why [`decode_leading_words`] stops before it).
pub const HEADER4_OPCODE: u8 = 0x41;

/// Header word 2 (`11 07`) parameter: `0x100`, constant across every unit
/// and both captured streams.
pub const WORD2_PARAM: u32 = 0x0000_0100;

/// Per-unit parameter rule for header word 1 (`11 05`) — the render
/// analogue of the compute block's parameter rule:
///
/// ```text
/// param1(i) = PARAM1_BASE + PARAM1_STRIDE * i
/// ```
///
/// Verified for i = 0, 1, 2 against `refs/tri_m6.cap` (0x00100000,
/// 0x00100300, 0x00100600). This is the stream's per-unit degree of
/// freedom, like `batch_stream`'s `PARAM_STRIDE`.
pub const PARAM1_BASE: u32 = 0x0010_0000;
pub const PARAM1_STRIDE: u32 = 0x0000_0300;

/// Header word 1 parameter for command unit `unit`.
pub fn unit_param1(unit: usize) -> u32 {
    PARAM1_BASE + PARAM1_STRIDE * unit as u32
}

// ---------------------------------------------------------------------------
// State-chain model — the decomposed wall region.
// ---------------------------------------------------------------------------

/// State-handle bytes: every state write in the wall region carries the
/// u32 handle `0x3020_80XX` (LE bytes `XX 80 20 30`); `XX` is the
/// block's phase byte (`0x04` for preambles; `0x24` / `0x1e` for the
/// capture's cores).
pub fn state_handle(xx: u8) -> [u8; 4] {
    [xx, 0x80, 0x20, 0x30]
}

/// Find every state handle in `stream`: `(offset, xx)` for each u32
/// `0x3020_80XX` (little-endian), in stream order.
pub fn scan_state_handles(stream: &[u8]) -> Vec<(usize, u8)> {
    let mut hits = Vec::new();
    for i in 0..stream.len().saturating_sub(3) {
        if stream[i + 1] == 0x80 && stream[i + 2] == 0x20 && stream[i + 3] == 0x30 {
            hits.push((i, stream[i]));
        }
    }
    hits
}

/// Core-chain command opcodes. A block's core is 8 state-write commands:
/// the first 4 are 10-byte `0x29` commands (trailing `00 00`), the last 4
/// are 8-byte `0x09` commands.
pub const CORE_OP_WIDE: u8 = 0x29;
pub const CORE_OP_NARROW: u8 = 0x09;
pub const CORE_CMD_COUNT: usize = 8;
/// Total emitted length of one core chain: 4x10 + 4x8 = 72 bytes.
pub const CORE_CHAIN_LEN: usize = 72;

/// Core-chain field rules (byte-exact against three captured cores: long
/// u0 XX=0x24, long u2's two cores XX=0x1e):
/// `sub(i) = (xx + CORE_SUB_OFFSET) - 8*i`,
/// `trail(i) = CORE_TRAIL_BASE - 16*i` (u16 LE), handle constant
/// [`state_handle`](fn@state_handle) per core.
const CORE_SUB_OFFSET: u8 = 0x39;
const CORE_TRAIL_BASE: u16 = 0x7070;

/// Emit one block's core state-write chain for phase byte `xx`
/// ([`CORE_CHAIN_LEN`] bytes).
///
/// STRUCTURE-VERIFIED ONLY: byte-identical to the three captured cores
/// (enforced by tests). The SEMANTICS of handle/sub/trail are not known
/// (Apple-proprietary G18 grammar, in no public source). Do not submit
/// these bytes to the GPU on the strength of this emitter alone.
pub fn emit_core_chain(xx: u8) -> Vec<u8> {
    let start = xx.wrapping_add(CORE_SUB_OFFSET);
    let mut out = Vec::with_capacity(CORE_CHAIN_LEN);
    for i in 0..CORE_CMD_COUNT {
        let wide = i < 4;
        out.push(if wide { CORE_OP_WIDE } else { CORE_OP_NARROW });
        out.push(start.wrapping_sub((8 * i) as u8));
        out.extend_from_slice(&state_handle(xx));
        out.extend_from_slice(&((CORE_TRAIL_BASE as i32 - 16 * i as i32) as u16).to_le_bytes());
        if wide {
            out.extend_from_slice(&[0x00, 0x00]);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Unit utilities — units are fixed-size, zero-padded command slots.
// ---------------------------------------------------------------------------

/// Split a render stream into `UNIT_STRIDE`-sized units. The capture's
/// stream is 3 full units plus a 270-byte non-unit tail (no `11 05`
/// header; a repeating `c3 xx (xx+0x14) 10` section — see NOTES).
///
/// Callers should truncate to the stream's effective length first (last
/// non-zero byte + 1 — the capture's `ext` convention used throughout
/// NOTES): captured memory regions are zero-padded to their full region
/// size, so splitting the raw buffer would yield trailing empty units.
pub fn split_units(stream: &[u8]) -> Vec<&[u8]> {
    stream.chunks(UNIT_STRIDE).collect()
}

/// Number of differing bytes between two equal-length units.
pub fn unit_diff(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).filter(|(x, y)| x != y).count()
}

/// Offsets where two equal-length units differ.
pub fn unit_diff_offsets(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b.iter())
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::CapEvent;

    fn stream_at(target: u64) -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        );
        let raw = std::fs::read(path).expect("read tri_m6.cap");
        let events = crate::cap::parse(&raw).expect("parse capture");
        events
            .iter()
            .find_map(|e| match e {
                CapEvent::Memory(m) if m.address == target => Some(m.data.clone()),
                _ => None,
            })
            .expect("stream region")
    }

    fn render_stream_b() -> Vec<u8> {
        stream_at(0x104dcc000)
    }

    fn render_stream_a() -> Vec<u8> {
        stream_at(0x104dc4000)
    }

    /// Effective stream length: last non-zero byte + 1 — the capture's
    /// `ext` convention (regions are zero-padded to full size).
    fn effective_len(data: &[u8]) -> usize {
        data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)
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

    /// The 4th header word's opcode is 0x41 in every observed lead (long
    /// u0/u1/u2 + short stream), though outside the 11/09 family.
    #[test]
    fn header4_opcode_is_41_in_every_lead() {
        let long = render_stream_b();
        for u in 0..3 {
            assert_eq!(long[u * UNIT_STRIDE + 0x12], HEADER4_OPCODE);
        }
        assert_eq!(render_stream_a()[0x12], HEADER4_OPCODE);
    }

    /// Header word 1's param follows the per-unit arithmetic rule.
    #[test]
    fn word1_param_follows_unit_rule() {
        let long = render_stream_b();
        for u in 0..3 {
            let p = u32::from_le_bytes(
                long[u * UNIT_STRIDE + 2..u * UNIT_STRIDE + 6]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(p, unit_param1(u), "unit {u} word-1 param");
        }
        assert_eq!(unit_param1(0), 0x0010_0000);
        assert_eq!(unit_param1(1), 0x0010_0300);
        assert_eq!(unit_param1(2), 0x0010_0600);
    }

    /// Header word 2 (`11 07` param) is the constant 0x100 in every unit
    /// and the short stream.
    #[test]
    fn word2_param_is_constant() {
        let long = render_stream_b();
        let short = render_stream_a();
        for u in 0..3 {
            let w = RenderWord::parse(&long[u * UNIT_STRIDE + 6..u * UNIT_STRIDE + 12]).unwrap();
            assert_eq!((w.opcode, w.subword, w.param), (0x11, 0x07, WORD2_PARAM));
        }
        let w = RenderWord::parse(&short[6..12]).unwrap();
        assert_eq!((w.opcode, w.subword, w.param), (0x11, 0x07, WORD2_PARAM));
    }

    /// Header word 3's subword is phase-dependent: 0x25 (long u0/u1),
    /// 0x1f (long u2), 0x19 (short stream).
    #[test]
    fn header_word3_subword_is_phase_dependent() {
        let long = render_stream_b();
        let short = render_stream_a();
        let sub3 = |s: &[u8], off: usize| s[off + 0x0d];
        assert_eq!(sub3(&long, 0), 0x25);
        assert_eq!(sub3(&long, UNIT_STRIDE), 0x25);
        assert_eq!(sub3(&long, 2 * UNIT_STRIDE), 0x1f);
        assert_eq!(sub3(&short, 0), 0x19);
    }

    /// The core-chain emitter reproduces all three captured cores
    /// byte-identically: u0 (XX=0x24) @0x32, u2 core 1 (XX=0x1e) @0x4a8,
    /// u2 core 2 @0x628.
    #[test]
    fn core_chain_reproduces_captured_cores() {
        let long = render_stream_b();
        let u0 = emit_core_chain(0x24);
        assert_eq!(u0.len(), CORE_CHAIN_LEN);
        assert_eq!(&long[0x32..0x32 + u0.len()], u0.as_slice(), "u0 core @0x32");
        let u2 = emit_core_chain(0x1e);
        assert_eq!(
            &long[0x4a8..0x4a8 + u2.len()],
            u2.as_slice(),
            "u2 core 1 @0x4a8"
        );
        assert_eq!(
            &long[0x628..0x628 + u2.len()],
            u2.as_slice(),
            "u2 core 2 @0x628"
        );
    }

    /// State-handle scan on unit0: 11 handles — 2 preamble XX=0x04 at
    /// 0x18/0x22, then 9 XX=0x24 at 0x2a..0x74.
    #[test]
    fn state_handle_scan_unit0() {
        let long = render_stream_b();
        let hits = scan_state_handles(&long[..UNIT_STRIDE]);
        assert_eq!(
            hits,
            vec![
                (0x18, 0x04),
                (0x22, 0x04),
                (0x2a, 0x24),
                (0x34, 0x24),
                (0x3e, 0x24),
                (0x48, 0x24),
                (0x52, 0x24),
                (0x5c, 0x24),
                (0x64, 0x24),
                (0x6c, 0x24),
                (0x74, 0x24),
            ]
        );
    }

    /// Unit diffs: u0 vs u1 = 1 byte (at +0x003, the per-unit param);
    /// u1 vs u2 = 454 bytes (a different phase).
    #[test]
    fn unit_diffs_match_capture() {
        let long = render_stream_b();
        let u0 = &long[..UNIT_STRIDE];
        let u1 = &long[UNIT_STRIDE..2 * UNIT_STRIDE];
        let u2 = &long[2 * UNIT_STRIDE..3 * UNIT_STRIDE];
        assert_eq!(unit_diff_offsets(u0, u1), vec![0x003]);
        assert_eq!(unit_diff(u0, u1), 1);
        assert_eq!(unit_diff(u1, u2), 454);
    }

    /// Units are fixed-size zero-padded slots (u0's content ends at 0x201,
    /// zero to 0x240), and the stream's 270-byte tail after 3 units is a
    /// separate non-unit section (no `11 05` header).
    #[test]
    fn units_are_zero_padded_slots() {
        let long = render_stream_b();
        let u0 = &long[..UNIT_STRIDE];
        assert_ne!(u0[0x201], 0);
        assert!(u0[0x202..].iter().all(|&b| b == 0));
        let ext = effective_len(&long);
        assert_eq!(ext, 1998, "capture ext convention");
        let units = split_units(&long[..ext]);
        assert_eq!(units.len(), 4, "3 full units + partial tail");
        assert_eq!(units[3].len(), 270, "tail length");
        assert_ne!(units[3][0], 0x11, "tail is not a unit header");
    }

    /// The short stream's lead: `11 05` (0x000f00a0), `11 07` (0x100),
    /// `11 19` (0x00040060) — then the same 0x41 header-4 wall byte.
    #[test]
    fn short_stream_lead_decodes() {
        let short = render_stream_a();
        let words = decode_leading_words(&short);
        assert_eq!(words.len(), 3);
        assert_eq!(
            (words[0].opcode, words[0].subword, words[0].param),
            (0x11, 0x05, 0x000f_00a0)
        );
        assert_eq!(
            (words[1].opcode, words[1].subword, words[1].param),
            (0x11, 0x07, WORD2_PARAM)
        );
        assert_eq!(
            (words[2].opcode, words[2].subword, words[2].param),
            (0x11, 0x19, 0x0004_0060)
        );
    }
}
