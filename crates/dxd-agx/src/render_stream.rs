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

// ---------------------------------------------------------------------------
// G18G render-stream synthetic assembler.
//
// Second RE pass: the captured draw stream is not merely "emittable in
// shape" — the full byte layout of both captured streams decomposes into
// named sections, and the assemblers below reproduce them BYTE-IDENTICALLY:
//
//   long  (refs/tri_m6.cap 0x104dcc000, 0x7d0 B / ext 0x7ce):
//     unit0 @0x000  [header 24][preamble A 26][core 72][prologue A 70][epilogue A 324]  = 516 B
//     unit1 @0x240  same except header.param1 += 0x300                                  = 516 B
//     unit2 @0x480  [header 24][preamble B 16][core 72][prologue B 70][epilogue B 236]  = 348 B
//     unit2 @0x600  same block with header.param1 = 0x001008c0 (starts at +0x180)      = 348 B
//     tail  @0x780  [prologue T 70][epilogue T 10]                                      =  80 B
//     (u0/u1 are zero-padded to their 0x240 slots; unit2's second block is
//      zero-padded to 0x180; everything past 0x7d0 is zero)
//
//   short (refs/tri_m6.cap 0x104dc4000, 0x8c B / ext 0x8a):
//     [header 24][preamble S 14][NO core][prologue S 70][epilogue S 32]  = 140 B
//
// The section boundaries are pinned by the capture's own `11 05` headers
// (one per block) and the `08 04 00 00` block terminators. The SYNTAX is
// now fully reproducible; the SEMANTICS of every field (state handle/sub/
// trail, preamble and prologue magic, the odd epilogue code byte rules) is
// still Apple-proprietary G18 grammar — so these emitters are structural
// oracles for the M2 method-1 template rewrite, NOT validated GPU programs.
// ---------------------------------------------------------------------------

/// Bytes of every block header: `[11 05 P1][11 07 0x100][11 S P3][41 T0 T1 T2 T3 T4]`.
pub const HEADER_LEN: usize = 24;

/// Bytes of the shared prologue template (see [`PrologueFields`]).
pub const PROLOGUE_LEN: usize = 70;

/// Bytes of each emitted block's core state-write chain (see
/// [`emit_core_chain`]).
pub const CORE_OFFSET_FROM_HEADER: usize = HEADER_LEN;

/// Per-block header fields. The header is always four 6-byte words:
///
/// ```text
/// 11 05 <param1:u32>
/// 11 07 00 01 00 00        (param 0x100, constant)
/// 11 <subword3> <param3:u32>
/// 41 <xx+3> 00 01 <tail3> <tail4>
/// ```
///
/// where `subword3 = xx + 1` and header word 4's second byte is `xx + 3`
/// (`xx` = [`Self::phase_byte`]). Those two relations hold in every
/// captured block (all three phases + short stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitHeader {
    /// Phase byte `XX` carried by the block's state handles / core chain
    /// (`0x24` phase A, `0x1e` phase B, `0x18` short stream).
    pub phase_byte: u8,
    /// Header word 1 parameter (`11 05 <param1>`).
    pub param1: u32,
    /// Header word 3 parameter (`11 <xx+1> <param3>`).
    pub param3: u32,
    /// Header word 4 fifth byte (`0x29` or `0x09` in the capture).
    pub tail3: u8,
    /// Header word 4 sixth byte (`0x1d`, `0x19`, `0x15` in the capture).
    pub tail4: u8,
}

impl UnitHeader {
    /// Emit the 24-byte block header.
    pub fn emit(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..2].copy_from_slice(&[0x11, 0x05]);
        out[2..6].copy_from_slice(&self.param1.to_le_bytes());
        out[6..8].copy_from_slice(&[0x11, 0x07]);
        out[8..12].copy_from_slice(&WORD2_PARAM.to_le_bytes());
        out[12] = 0x11;
        out[13] = self.phase_byte.wrapping_add(1);
        out[14..18].copy_from_slice(&self.param3.to_le_bytes());
        out[18] = HEADER4_OPCODE;
        out[19] = self.phase_byte.wrapping_add(3);
        out[20] = 0x00;
        out[21] = 0x01;
        out[22] = self.tail3;
        out[23] = self.tail4;
        out
    }
}

/// Phase preamble variants. Each is a fixed byte sequence placed directly
/// after the header and before the core chain (long blocks only; the short
/// stream has no core and its preamble sits right before the prologue).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preamble {
    /// Long stream units 0/1 (phase XX=0x24), 26 bytes.
    PhaseA,
    /// Long stream unit 2 / second block (phase XX=0x1e), 16 bytes.
    PhaseB,
    /// Short stream (phase XX=0x18), 14 bytes.
    Short,
}

impl Preamble {
    /// Emit the preamble bytes.
    pub fn emit(self) -> &'static [u8] {
        match self {
            Self::PhaseA => &[
                0x04, 0x80, 0x20, 0x30, 0x60, 0x70, 0x00, 0x01, 0x09, 0x15, 0x04, 0x80, 0x20, 0x30,
                0x00, 0x70, 0x29, 0x65, 0x24, 0x80, 0x20, 0x30, 0x00, 0x50, 0x80, 0x00,
            ],
            Self::PhaseB => &[
                0x04, 0x80, 0x20, 0x30, 0x20, 0x60, 0x00, 0x02, 0x09, 0x15, 0x04, 0x80, 0x20, 0x30,
                0x00, 0x50,
            ],
            Self::Short => &[
                0x04, 0x80, 0x20, 0x30, 0x00, 0x50, 0x09, 0x19, 0x18, 0x80, 0x20, 0x30, 0x00, 0x50,
            ],
        }
    }
}

/// The 70-byte prologue template with its seven varying fields. All bytes
/// not listed here are constant across the four captured prologues (long
/// A/B, final tail T, short S); offsets are relative to the prologue start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrologueFields {
    /// Byte 1 (`0xd6` normal, `0xd4` short stream).
    pub lead: u8,
    /// Bytes 4..8 (`08 00 32 00`; zero on the short stream).
    pub word04: [u8; 4],
    /// Bytes 12..16 (`d1`-tagged u32 LE).
    pub word12: u32,
    /// Bytes 18..21 (`60 30 00` on the final tail and short stream).
    pub word18: [u8; 3],
    /// Byte 22 (`0x10` phase A, `0x02` phase B, `0x01` tail/short).
    pub byte22: u8,
    /// Bytes 24..27 (`00 02 00` A, `40 01 00` B, `00 00 00` T, `80 00 00` S).
    pub word24: [u8; 3],
    /// Byte 49 (`0x02` long blocks, `0x04` short stream).
    pub byte49: u8,
}

impl PrologueFields {
    /// Emit the 70-byte prologue.
    pub fn emit(&self) -> [u8; PROLOGUE_LEN] {
        let mut out = PROLOGUE_BASE;
        out[1] = self.lead;
        out[4..8].copy_from_slice(&self.word04);
        out[12..16].copy_from_slice(&self.word12.to_le_bytes());
        out[18..21].copy_from_slice(&self.word18);
        out[22] = self.byte22;
        out[24..27].copy_from_slice(&self.word24);
        out[49] = self.byte49;
        out
    }
}

/// Constant bytes of the prologue template (phase A values); every byte
/// [`PrologueFields`] does not list is fixed across the capture.
const PROLOGUE_BASE: [u8; PROLOGUE_LEN] = [
    0x00, 0xd6, 0x00, 0x00, 0x08, 0x00, 0x32, 0x00, 0x00, 0x00, 0x00, 0xd1, 0x43, 0x01, 0x08, 0x00,
    0x00, 0x01, 0x00, 0x00, 0x00, 0xd0, 0x10, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x11, 0x03, 0x00, 0x00, 0x00, 0x00, 0x21, 0x02, 0x01, 0x00, 0x00, 0x08, 0x00, 0x00, 0x11, 0x01,
    0x00, 0x02, 0x00, 0x00, 0x2b, 0x01, 0x01, 0x03, 0x00, 0x40, 0x01, 0x08, 0x11, 0x03, 0x00, 0x01,
    0x00, 0x00, 0x10, 0x52, 0x0d, 0x00,
];

/// Prologue field values for the four captured prologues.
pub const PROLOGUE_A: PrologueFields = PrologueFields {
    lead: 0xd6,
    word04: [0x08, 0x00, 0x32, 0x00],
    word12: 0x0008_0143,
    word18: [0x00, 0x00, 0x00],
    byte22: 0x10,
    word24: [0x00, 0x02, 0x00],
    byte49: 0x02,
};
pub const PROLOGUE_B: PrologueFields = PrologueFields {
    lead: 0xd6,
    word04: [0x08, 0x00, 0x32, 0x00],
    word12: 0x0000_2803,
    word18: [0x00, 0x00, 0x00],
    byte22: 0x02,
    word24: [0x40, 0x01, 0x00],
    byte49: 0x02,
};
pub const PROLOGUE_T: PrologueFields = PrologueFields {
    lead: 0xd6,
    word04: [0x08, 0x00, 0x32, 0x00],
    word12: 0x0000_06c0,
    word18: [0x60, 0x30, 0x00],
    byte22: 0x01,
    word24: [0x00, 0x00, 0x00],
    byte49: 0x02,
};
pub const PROLOGUE_S: PrologueFields = PrologueFields {
    lead: 0xd4,
    word04: [0x00, 0x00, 0x00, 0x00],
    word12: 0x0000_0781,
    word18: [0x60, 0x30, 0x00],
    byte22: 0x01,
    word24: [0x80, 0x00, 0x00],
    byte49: 0x04,
};

/// Epilogue variants (the post-prologue body of each block). All end with
/// the `08 04 00 00` block terminator except [`Self::FinalTail`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Epilogue {
    /// Phase A (long units 0/1), 324 bytes. A `c3 a b 10` state-write
    /// ladder: 4 single pairs, 6 `(a, a+8)` pairs, then 7 descending
    /// `(base+d, base+d+8)` groups (d = 0,2,4,6) followed by the fixed
    /// `07 10 00 04 00 00 e1 ...` render-state block.
    PhaseA,
    /// Phase B (long unit 2, both blocks), 166 bytes. `c3` ladder with
    /// stride `+0x14` over eight descending bases, then terminator.
    PhaseB,
    /// Short stream, 32 bytes. One `e3` pair + 3 `c3` pairs + fixed tail.
    Short,
    /// Final tail (long stream @0x780), 10 bytes: `9f 17 00 04 00 00`
    /// followed by the block terminator.
    FinalTail,
}

impl Epilogue {
    /// Emit the epilogue bytes.
    pub fn emit(self) -> Vec<u8> {
        match self {
            Self::PhaseA => emit_epilogue_a(),
            Self::PhaseB => emit_epilogue_b(),
            Self::Short => emit_epilogue_short(),
            Self::FinalTail => {
                let mut out = vec![0x9f, 0x17, 0x00, 0x04, 0x00, 0x00];
                out.extend_from_slice(&BLOCK_TERMINATOR);
                out
            }
        }
    }
}

/// The four-byte block terminator present at the end of every emitted
/// non-header section (`08 04 00 00`).
pub const BLOCK_TERMINATOR: [u8; 4] = [0x08, 0x04, 0x00, 0x00];

fn push_c3(out: &mut Vec<u8>, a: u8, b: u8) {
    out.extend_from_slice(&[0xc3, a, b, 0x10]);
}

fn emit_epilogue_a() -> Vec<u8> {
    let mut out = Vec::with_capacity(324);
    out.extend_from_slice(&[0x83, 0x18, 0x00, 0x10, 0x83, 0x1a, 0x00, 0x10]);
    out.extend_from_slice(&[0xa3, 0x08, 0x1c, 0x10, 0x02, 0x00]);
    // e3 pairs: x = 0x08, 0x0a, 0x0c, 0x0e; third byte is x+0x14 except the
    // last pair, whose third byte is x+0x15 (captured quirk, pinned).
    out.extend_from_slice(&[0xe3, 0x08, 0x1c, 0xa4, 0x00, 0x00]);
    for x in [0x0a, 0x0c, 0x0e] {
        out.extend_from_slice(&[0x83, x, x + 0x14, 0x10]);
        let third = if x == 0x0e { x + 0x15 } else { x + 0x14 };
        out.extend_from_slice(&[0xe3, x, third, 0xa4, 0x00, 0x00]);
    }
    for a in [0u8, 2, 4, 6] {
        push_c3(&mut out, a, a + 0x14);
    }
    for (a, b) in [
        (0x5c, 0x64),
        (0x5e, 0x66),
        (0x54, 0x5c),
        (0x56, 0x5e),
        (0x58, 0x60),
        (0x5a, 0x62),
    ] {
        push_c3(&mut out, a, b);
    }
    for base in [0x4cu8, 0x44, 0x3c, 0x34, 0x2c, 0x24, 0x1c] {
        for d in [0u8, 2, 4, 6] {
            push_c3(&mut out, base + d, base + d + 8);
        }
    }
    out.extend_from_slice(&[
        0x07, 0x10, 0x00, 0x04, 0x00, 0x00, 0xe1, 0x05, 0x08, 0x00, 0x06, 0x28, 0x00, 0x00, 0x30,
        0x00, 0xe1, 0x07, 0x0a, 0x00, 0x00, 0x20, 0xe1, 0x01, 0x0c, 0x05, 0x00, 0x40, 0xe1, 0x03,
        0x0e, 0x00, 0x00, 0x00, 0x29, 0x07, 0x04, 0x80, 0x0c, 0x30, 0x88, 0x00, 0x82, 0x01, 0x00,
        0x0f, 0x00, 0x00, 0x60, 0x00, 0xa3, 0x84, 0x01, 0x00, 0x03, 0x00, 0x33, 0x84, 0x00, 0x00,
        0x00, 0x00, 0x83, 0x14, 0x84, 0x10, 0x83, 0x05, 0x01, 0x00, 0x23, 0x10, 0x86, 0xff, 0xc2,
        0x12, 0x40, 0x10, 0x83, 0x16, 0x04, 0x10, 0xda, 0x84, 0x07, 0xfe, 0x1e, 0x80, 0x00, 0x52,
        0x30, 0x80, 0xb7, 0x00, 0x00, 0x1a, 0x36, 0x00, 0xa1, 0x02, 0x38, 0x86, 0x00, 0x34, 0x00,
        0x00, 0x63, 0x18, 0x02, 0xff, 0xc1, 0x12, 0x40, 0x10, 0xc3, 0x1a, 0x04, 0x10,
    ]);
    out.extend_from_slice(&BLOCK_TERMINATOR);
    out
}

fn emit_epilogue_b() -> Vec<u8> {
    let mut out = Vec::with_capacity(236);
    out.extend_from_slice(&[
        0x83, 0x4a, 0x00, 0x10, 0x83, 0x4c, 0x00, 0x10, 0x83, 0x4e, 0x00, 0x10, 0xe3, 0x04, 0x18,
        0x10, 0x02, 0x00,
    ]);
    for a in [6u8, 8, 0, 2] {
        push_c3(&mut out, a, a + 0x14);
    }
    for base in [0x42u8, 0x3a, 0x32, 0x2a, 0x22, 0x1a, 0x12, 0x0a] {
        for d in [0u8, 2, 4, 6] {
            push_c3(&mut out, base + d, base + d + 0x14);
        }
    }
    out.extend_from_slice(&BLOCK_TERMINATOR);
    out
}

fn emit_epilogue_short() -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&[0xe3, 0x00, 0x14, 0x10, 0x02, 0x00]);
    for a in [2u8, 4, 6] {
        push_c3(&mut out, a, a + 0x14);
    }
    out.extend_from_slice(&[0xa3, 0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x30, 0x00]);
    out.extend_from_slice(&BLOCK_TERMINATOR);
    out
}

/// Assemble one long-style block: header + preamble + core + prologue +
/// epilogue. The core chain's phase byte is `header.phase_byte`.
pub fn emit_block(
    header: &UnitHeader,
    preamble: Preamble,
    prologue: &PrologueFields,
    epilogue: Epilogue,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&header.emit());
    out.extend_from_slice(preamble.emit());
    out.extend_from_slice(&emit_core_chain(header.phase_byte));
    out.extend_from_slice(&prologue.emit());
    out.extend_from_slice(&epilogue.emit());
    out
}

/// Assemble the core-less short-stream form: header + preamble + prologue
/// + epilogue.
pub fn emit_short_block(
    header: &UnitHeader,
    preamble: Preamble,
    prologue: &PrologueFields,
    epilogue: Epilogue,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&header.emit());
    out.extend_from_slice(preamble.emit());
    out.extend_from_slice(&prologue.emit());
    out.extend_from_slice(&epilogue.emit());
    out
}

/// Captured block headers (pinned from `refs/tri_m6.cap`).
pub const CAPTURE_U0_HEADER: UnitHeader = UnitHeader {
    phase_byte: 0x24,
    param1: 0x0010_0000,
    param3: 0x0004_02e0,
    tail3: 0x29,
    tail4: 0x1d,
};
pub const CAPTURE_U1_HEADER: UnitHeader = UnitHeader {
    phase_byte: 0x24,
    param1: 0x0010_0300,
    param3: 0x0004_02e0,
    tail3: 0x29,
    tail4: 0x1d,
};
pub const CAPTURE_U2_HEADER: UnitHeader = UnitHeader {
    phase_byte: 0x1e,
    param1: 0x0010_0600,
    param3: 0x0004_03e0,
    tail3: 0x29,
    tail4: 0x19,
};
pub const CAPTURE_U2_SECOND_HEADER: UnitHeader = UnitHeader {
    phase_byte: 0x1e,
    param1: 0x0010_08c0,
    param3: 0x0004_03e0,
    tail3: 0x29,
    tail4: 0x19,
};
pub const CAPTURE_SHORT_HEADER: UnitHeader = UnitHeader {
    phase_byte: 0x18,
    param1: 0x000f_00a0,
    param3: 0x0004_0060,
    tail3: 0x09,
    tail4: 0x15,
};

/// Total length of the captured long render stream (`0x7d0`).
pub const LONG_STREAM_LEN: usize = 0x7d0;
/// Total length of the captured short render stream (`0x8c`).
pub const SHORT_STREAM_LEN: usize = 0x8c;
/// Block slot stride inside the long stream's unit 2 (`0x180`).
pub const BLOCK_SLOT_STRIDE: usize = 0x180;
/// Length of one 348-byte phase-B block (`0x15c`).
pub const PHASE_B_BLOCK_LEN: usize = 348;

fn pad_to(out: &mut Vec<u8>, len: usize) {
    debug_assert!(out.len() <= len, "section overflows its slot");
    out.resize(len, 0);
}

/// Assemble the full captured G18G long render stream's effective
/// template bytes (`0x7d0` bytes; the capture's `ext` is `0x7ce` because
/// the final terminator ends in two zero bytes). Byte-identical to
/// `refs/tri_m6.cap` region `0x104dcc000[..0x7d0]` (enforced by tests).
pub fn emit_g18g_long_stream() -> Vec<u8> {
    let mut out = Vec::with_capacity(LONG_STREAM_LEN);
    out.extend_from_slice(&emit_block(
        &CAPTURE_U0_HEADER,
        Preamble::PhaseA,
        &PROLOGUE_A,
        Epilogue::PhaseA,
    ));
    pad_to(&mut out, UNIT_STRIDE);
    out.extend_from_slice(&emit_block(
        &CAPTURE_U1_HEADER,
        Preamble::PhaseA,
        &PROLOGUE_A,
        Epilogue::PhaseA,
    ));
    pad_to(&mut out, 2 * UNIT_STRIDE);
    out.extend_from_slice(&emit_block(
        &CAPTURE_U2_HEADER,
        Preamble::PhaseB,
        &PROLOGUE_B,
        Epilogue::PhaseB,
    ));
    pad_to(&mut out, 2 * UNIT_STRIDE + BLOCK_SLOT_STRIDE);
    out.extend_from_slice(&emit_block(
        &CAPTURE_U2_SECOND_HEADER,
        Preamble::PhaseB,
        &PROLOGUE_B,
        Epilogue::PhaseB,
    ));
    // Tail sits at 0x780 = unit2 start (0x480) + two 0x180 blocks.
    pad_to(&mut out, 2 * UNIT_STRIDE + 2 * BLOCK_SLOT_STRIDE);
    let mut tail = Vec::with_capacity(80);
    tail.extend_from_slice(&PROLOGUE_T.emit());
    tail.extend_from_slice(&Epilogue::FinalTail.emit());
    out.extend_from_slice(&tail);
    pad_to(&mut out, LONG_STREAM_LEN);
    out
}

/// Assemble the full captured G18G short render stream (`0x8c` bytes;
/// capture `ext` is `0x8a`). Byte-identical to region `0x104dc4000[..0x8c]`.
pub fn emit_g18g_short_stream() -> Vec<u8> {
    emit_short_block(
        &CAPTURE_SHORT_HEADER,
        Preamble::Short,
        &PROLOGUE_S,
        Epilogue::Short,
    )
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

    fn capture_bytes() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        );
        std::fs::read(path).expect("read tri_m6.cap")
    }

    /// The synthetic assembler reproduces the captured long render stream
    /// (0x7d0 bytes) byte-for-byte, and its 0x240/0x180 slots are zero-padded.
    #[test]
    fn synthetic_long_stream_matches_capture() {
        let cap = render_stream_b();
        let asm = emit_g18g_long_stream();
        assert_eq!(asm.len(), LONG_STREAM_LEN);
        assert_eq!(asm, cap[..LONG_STREAM_LEN], "long stream bytes");
        assert!(
            cap[LONG_STREAM_LEN..].iter().all(|&b| b == 0),
            "capture region is zero-padded past the template"
        );
        // Long stream's effective length (capture `ext` convention).
        assert_eq!(effective_len(&asm), 0x7ce);
    }

    /// The synthetic assembler reproduces the captured short render stream
    /// (0x8c bytes) byte-for-byte; the stream has no core chain.
    #[test]
    fn synthetic_short_stream_matches_capture() {
        let cap = render_stream_a();
        let asm = emit_g18g_short_stream();
        assert_eq!(asm.len(), SHORT_STREAM_LEN);
        assert_eq!(asm, cap[..SHORT_STREAM_LEN], "short stream bytes");
        assert!(cap[SHORT_STREAM_LEN..].iter().all(|&b| b == 0));
        assert_eq!(effective_len(&asm), 0x8a);
        // No core chain: the prologue's `00 d6/d4` lead sits right after the
        // 14-byte preamble (offset 0x18 + 0x0e = 0x26).
        assert_eq!(asm[0x26], 0x00);
        assert_eq!(asm[0x27], PROLOGUE_S.lead);
    }

    /// Section lengths and zero-padded slot boundaries match the capture.
    #[test]
    fn synthetic_sections_match_capture_slots() {
        let long = emit_g18g_long_stream();
        assert_eq!(
            emit_block(
                &CAPTURE_U0_HEADER,
                Preamble::PhaseA,
                &PROLOGUE_A,
                Epilogue::PhaseA
            )
            .len(),
            0x204
        );
        assert!(long[0x204..0x240].iter().all(|&b| b == 0), "u0 slot pad");
        assert!(long[0x444..0x480].iter().all(|&b| b == 0), "u1 slot pad");
        assert_eq!(PHASE_B_BLOCK_LEN, 0x15c);
        assert!(long[0x480 + 0x15c..0x600].iter().all(|&b| b == 0));
        assert!(long[0x600 + 0x15c..0x780].iter().all(|&b| b == 0));
        assert_eq!(0x600, 2 * UNIT_STRIDE + BLOCK_SLOT_STRIDE);
        assert_eq!(0x780, 2 * UNIT_STRIDE + 2 * BLOCK_SLOT_STRIDE);
        assert_eq!(long[0x780..0x782], [0x00, PROLOGUE_T.lead]);
        let tail = &long[0x780..LONG_STREAM_LEN];
        assert_eq!(tail.len(), PROLOGUE_LEN + 10);
        assert_eq!(
            &tail[PROLOGUE_LEN..],
            &[0x9f, 0x17, 0x00, 0x04, 0x00, 0x00, 0x08, 0x04, 0x00, 0x00]
        );
        assert_eq!(
            emit_short_block(
                &CAPTURE_SHORT_HEADER,
                Preamble::Short,
                &PROLOGUE_S,
                Epilogue::Short
            )
            .len(),
            0x8c
        );
    }

    /// Header arithmetic rules hold for every captured block: subword3 =
    /// XX+1, header4 byte1 = XX+3, opcode 0x41, word2 param 0x100.
    #[test]
    fn synthetic_headers_follow_capture_rules() {
        let long = render_stream_b();
        let cases = [
            (0x000usize, CAPTURE_U0_HEADER, 0x24u8),
            (0x240, CAPTURE_U1_HEADER, 0x24),
            (0x480, CAPTURE_U2_HEADER, 0x1e),
            (0x600, CAPTURE_U2_SECOND_HEADER, 0x1e),
        ];
        for (off, header, xx) in cases {
            let bytes = header.emit();
            assert_eq!(bytes, long[off..off + HEADER_LEN], "header @{off:#x}");
            assert_eq!(bytes[13], xx + 1, "subword3 rule @{off:#x}");
            assert_eq!(bytes[18], HEADER4_OPCODE);
            assert_eq!(bytes[19], xx + 3, "header4 byte1 rule @{off:#x}");
            assert_eq!((bytes[20], bytes[21]), (0x00, 0x01));
        }
        let short = stream_at(0x104dc4000);
        let bytes = CAPTURE_SHORT_HEADER.emit();
        assert_eq!(bytes, short[..HEADER_LEN]);
        assert_eq!(bytes[13], 0x18 + 1);
        assert_eq!(bytes[19], 0x18 + 3);
    }

    /// The four prologue field sets reproduce the captured 70-byte prologues.
    #[test]
    fn synthetic_prologues_match_capture() {
        let long = render_stream_b();
        let short = render_stream_a();
        let cases: [(&str, &[u8], &PrologueFields); 4] = [
            ("A", &long[0x7a..0x7a + PROLOGUE_LEN], &PROLOGUE_A),
            ("B", &long[0x4f0..0x4f0 + PROLOGUE_LEN], &PROLOGUE_B),
            ("T", &long[0x780..0x780 + PROLOGUE_LEN], &PROLOGUE_T),
            ("S", &short[0x26..0x26 + PROLOGUE_LEN], &PROLOGUE_S),
        ];
        for (name, captured, fields) in cases {
            assert_eq!(&fields.emit()[..], captured, "prologue {name}");
        }
        // Only the listed offsets vary between the four captured prologues.
        let varying = [
            1usize, 4, 5, 6, 7, 12, 13, 14, 15, 18, 19, 20, 22, 24, 25, 26, 49,
        ];
        let a = PROLOGUE_A.emit();
        for fields in [&PROLOGUE_B, &PROLOGUE_T, &PROLOGUE_S] {
            let p = fields.emit();
            for i in 0..PROLOGUE_LEN {
                if !varying.contains(&i) {
                    assert_eq!(a[i], p[i], "byte {i} must be constant across prologues");
                }
            }
        }
    }

    /// The method-1 template's StreamLong / StreamShort regions agree with
    /// the synthetic assembler byte-for-byte.
    #[test]
    fn template_regions_agree_with_synthetic_streams() {
        use crate::render_template::{RegionRole, RenderTemplate};
        let raw = capture_bytes();
        let tmpl = RenderTemplate::from_capture(&raw).expect("template");
        let long = tmpl.region(RegionRole::StreamLong).expect("long region");
        assert_eq!(long.data[..LONG_STREAM_LEN], emit_g18g_long_stream()[..]);
        assert_eq!(long.effective_len, 0x7ce);
        let short = tmpl.region(RegionRole::StreamShort).expect("short region");
        assert_eq!(short.data[..SHORT_STREAM_LEN], emit_g18g_short_stream()[..]);
        assert_eq!(short.effective_len, 0x8a);
    }
}
