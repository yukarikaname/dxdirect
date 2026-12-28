//! G18G batched-compute command-stream authoring.
//!
//! The 192-byte per-dispatch command block is a FIXED template (decoded
//! from `refs/m6_batch.cap` + `refs/applegpu-m6-add.cap`; see
//! `backends/agx/NOTES-macos27-G18.md`, "192B command-block parameter
//! semantics DECODED"). The single-dispatch add block is byte-identical to
//! the batch's block 0 except for one field, and the two captures carry
//! different buffer VAs — so the block is a fixed command-grammar template.
//!
//! The ONLY per-dispatch degree of freedom is a u32 at byte offset 2:
//!
//! ```text
//! param(i) = PARAM_BASE + PARAM_STRIDE * i
//! ```
//!
//! (u16 base 0x1ba0 advancing +32 per dispatch). Buffer bindings ride in
//! the trap-aux descriptor blocks the session sets up at resource creation,
//! not in this stream. dxdirect therefore authors its own N-dispatch stream
//! by replicating the template and writing `param(i)` per block — no capture
//! replay. Authoring a DIFFERENT kernel still needs the full instruction
//! grammar; authoring the add workload at an arbitrary N is mechanical.

/// One command block (one dispatch) in bytes.
pub const BLOCK_SIZE: usize = 192;
/// Byte offset of the per-dispatch parameter u32 within a block.
pub const PARAM_OFFSET: usize = 2;
/// The fixed parameter base (u32 at PARAM_OFFSET for dispatch 0).
pub const PARAM_BASE: u32 = 0x000e_1ba0;
/// Per-dispatch parameter stride.
pub const PARAM_STRIDE: u32 = 32;

/// The fixed 192-byte G18G compute command-block template (the add kernel's
/// first dispatch, verbatim from the capture; bytes [2:6] are overwritten
/// per dispatch by [`author_stream`]).
pub const TEMPLATE: [u8; BLOCK_SIZE] = [
    0x11, 0x05, 0xa0, 0x1b, 0x0e, 0x00, 0x11, 0x07, 0x00, 0x01, 0x00, 0x00, 0x11, 0x21, 0x20, 0x80,
    0x01, 0x00, 0x41, 0x23, 0x00, 0x01, 0x09, 0x1d, 0x04, 0x80, 0x20, 0x30, 0x10, 0x50, 0x09, 0x15,
    0x04, 0x80, 0x20, 0x30, 0x00, 0x70, 0x09, 0x21, 0x20, 0x80, 0x20, 0x30, 0x00, 0x50, 0x00, 0xd4,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xd1, 0xc0, 0x06, 0x00, 0x00, 0x00, 0x01,
    0x60, 0x30, 0x00, 0xd0, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x03,
    0x00, 0x00, 0x00, 0x00, 0x21, 0x02, 0x01, 0x00, 0x00, 0x08, 0x00, 0x00, 0x11, 0x01, 0x00, 0x02,
    0x00, 0x00, 0x2b, 0x01, 0x01, 0x03, 0x00, 0x40, 0x01, 0x08, 0x11, 0x03, 0x00, 0x01, 0x00, 0x00,
    0x10, 0x52, 0x0d, 0x00, 0xe3, 0x08, 0x1c, 0x10, 0x02, 0x00, 0xc3, 0x0a, 0x1e, 0x10, 0xc3, 0x00,
    0x14, 0x10, 0xc3, 0x02, 0x16, 0x10, 0xc3, 0x04, 0x18, 0x10, 0xc3, 0x06, 0x1a, 0x10, 0xc3, 0x0c,
    0x20, 0x10, 0xc3, 0x0e, 0x22, 0x10, 0xa3, 0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x30, 0x00,
    0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Author an N-dispatch compute stream: N copies of [`TEMPLATE`] with the
/// per-dispatch parameter u32 at [`PARAM_OFFSET`] set to
/// `PARAM_BASE + PARAM_STRIDE * i`.
pub fn author_stream(dispatches: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dispatches * BLOCK_SIZE);
    for i in 0..dispatches {
        let mut block = TEMPLATE;
        let param = PARAM_BASE
            .checked_add(PARAM_STRIDE * i as u32)
            .expect("parameter stride overflow");
        block[PARAM_OFFSET..PARAM_OFFSET + 4].copy_from_slice(&param.to_le_bytes());
        out.extend_from_slice(&block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::CapEvent;

    /// The parameter rule: dispatch i carries PARAM_BASE + 32*i at +0x02.
    #[test]
    fn parameter_rule_is_pinned() {
        let stream = author_stream(4);
        for i in 0..4 {
            let param = u32::from_le_bytes(
                stream[i * BLOCK_SIZE + PARAM_OFFSET..][..4]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(param, PARAM_BASE + PARAM_STRIDE * i as u32);
        }
        assert_eq!(stream.len(), 4 * BLOCK_SIZE);
    }

    /// A single authored dispatch equals the template with the base param.
    #[test]
    fn single_dispatch_is_the_template() {
        let stream = author_stream(1);
        assert_eq!(&stream[..PARAM_OFFSET], &TEMPLATE[..PARAM_OFFSET]);
        assert_eq!(
            u32::from_le_bytes(stream[PARAM_OFFSET..][..4].try_into().unwrap()),
            PARAM_BASE
        );
    }

    /// The authored 64-dispatch stream reproduces the captured batch stream
    /// byte for byte (parsed from refs/m6_batch.cap via the capture parser).
    #[test]
    fn authored_stream_matches_the_capture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/m6_batch.cap"
        );
        let raw = std::fs::read(path).expect("read m6_batch.cap");
        let events = crate::cap::parse(&raw).expect("parse capture");
        // The command stream is the `0x11 05`-headed memory region.
        let captured = events
            .iter()
            .find_map(|e| match e {
                CapEvent::Memory(m) if m.kind == 1 && m.data.starts_with(&TEMPLATE[..2]) => {
                    Some(m.data.clone())
                }
                _ => None,
            })
            .expect("command stream region");
        let authored = author_stream(64);
        // The captured region is padded to a page multiple; the stream is
        // its first 64*BLOCK_SIZE bytes (the nonzero extent ends inside the
        // last block).
        assert!(
            captured.len() >= authored.len(),
            "capture region {} shorter than authored {}",
            captured.len(),
            authored.len()
        );
        assert_eq!(
            &captured[..authored.len()],
            authored.as_slice(),
            "authored 64-dispatch stream must match the capture byte for byte"
        );
        assert!(
            captured[authored.len()..].iter().all(|&b| b == 0),
            "capture padding after the stream must be zero"
        );
    }
}
