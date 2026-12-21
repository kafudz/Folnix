//! Minimal LZMA1 decoder (7z payloads). Standard range-coder
//! format with literal/match/rep-match decoding and end markers;
//! malformed streams are rejected as invalid data.
//!
//! The decoder is stateful so LZMA2 chunks can carry dictionary
//! and probability state across chunk boundaries (reset kinds
//! 1-3 reinitialise state/props/dictionary as the format requires).
use std::io;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

const PROB_INIT: u16 = 1024; // 1<<(11)/2, probability-model total 2048

struct Dec<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> Dec<'a> {
    fn new(data: &'a [u8]) -> io::Result<Self> {
        if data.len() < 5 || data[0] != 0 {
            return Err(invalid("7z: bad LZMA stream"));
        }
        let mut code = 0u32;
        for &b in &data[1..5] {
            code = (code << 8) | u32::from(b);
        }
        Ok(Self {
            data,
            pos: 5,
            range: 0xFFFF_FFFF,
            code,
        })
    }
    fn byte(&mut self) -> io::Result<u8> {
        let b = self
            .data
            .get(self.pos)
            .copied()
            .ok_or_else(|| invalid("7z: truncated LZMA stream"))?;
        self.pos += 1;
        Ok(b)
    }
    fn norm(&mut self) -> io::Result<()> {
        if self.range < 0x0100_0000 {
            self.code = (self.code << 8) | u32::from(self.byte()?);
            self.range <<= 8;
        }
        Ok(())
    }
    fn bit(&mut self, prob: &mut u16) -> io::Result<u32> {
        // Normalize before decoding (as reference decoders do);
        // normalizing after would desync at direct-bits boundaries.
        self.norm()?;
        let bound = (self.range >> 11) * u32::from(*prob);
        let bit = if self.code < bound {
            *prob += (0x800 - *prob) >> 5;
            self.range = bound;
            0
        } else {
            *prob -= *prob >> 5;
            self.code -= bound;
            self.range -= bound;
            1
        };
        Ok(bit)
    }
    fn tree(&mut self, probs: &mut [u16], start: usize, levels: u32) -> io::Result<u32> {
        let mut m = 1usize;
        for _ in 0..levels {
            m = (m << 1) + self.bit(&mut probs[start + m])? as usize;
        }
        Ok((m - (1usize << levels)) as u32)
    }
    fn reverse_tree(&mut self, probs: &mut [u16], start: usize, len: usize) -> io::Result<u32> {
        let mut symbol = 1usize;
        let mut i = 0u32;
        let mut result = 0u32;
        while symbol < len {
            let bit = self.bit(&mut probs[start + symbol])?;
            symbol = (symbol << 1) + bit as usize;
            result |= bit << i;
            i += 1;
        }
        Ok(result)
    }
    fn direct_bits(&mut self, count: u32) -> io::Result<u32> {
        let mut result = 0u32;
        for _ in 0..count {
            self.norm()?;
            self.range >>= 1;
            if self.code >= self.range {
                self.code -= self.range;
                result = (result << 1) | 1;
            } else {
                result <<= 1;
            }
        }
        Ok(result)
    }
}

#[derive(Default)]
struct LenCoder {
    choice: u16,
    choice2: u16,
    low: Vec<u16>,
    mid: Vec<u16>,
    high: Vec<u16>,
}

impl LenCoder {
    fn new(pos_states: usize) -> Self {
        Self {
            choice: PROB_INIT,
            choice2: PROB_INIT,
            low: vec![PROB_INIT; 8 * pos_states],
            mid: vec![PROB_INIT; 8 * pos_states],
            high: vec![PROB_INIT; 256],
        }
    }
    fn decode(&mut self, dec: &mut Dec<'_>, pos_state: usize) -> io::Result<u32> {
        if dec.bit(&mut self.choice)? == 0 {
            let base = pos_state * 8;
            Ok(dec.tree(&mut self.low, base, 3)?)
        } else if dec.bit(&mut self.choice2)? == 0 {
            let base = pos_state * 8;
            Ok(8 + dec.tree(&mut self.mid, base, 3)?)
        } else {
            Ok(16 + dec.tree(&mut self.high, 0, 8)?)
        }
    }
}

/// Offsets/lengths of the per-distance-slot "special" probability
/// trees (slots 4..=13): lengths 2,2,4,4,8,8,16,16,32,32.
const DIST_SPECIAL_BASE: [usize; 10] = [0, 2, 4, 8, 12, 20, 28, 44, 60, 92];
const DIST_SPECIAL_LEN: [usize; 10] = [2, 2, 4, 4, 8, 8, 16, 16, 32, 32];

pub(crate) struct Decoder {
    lp: u32,
    lc: u32,
    pos_states: usize,
    is_match: Vec<u16>,
    is_rep: Vec<u16>,
    is_rep_g0: Vec<u16>,
    is_rep_g1: Vec<u16>,
    is_rep_g2: Vec<u16>,
    is_rep_long: Vec<u16>,
    len_coder: LenCoder,
    rep_len_coder: LenCoder,
    literal: Vec<u16>,
    dist_slots: Vec<u16>,
    dist_special: Vec<u16>,
    dist_align: Vec<u16>,
    state: usize,
    reps: [u32; 4],
    /// Total bytes decoded since the last dictionary reset. Kept
    /// separate from `dict.len()` because the dictionary storage is
    /// windowed (trimmed to `dict_limit`), while pos-state and
    /// literal contexts are functions of the absolute position.
    pos: usize,
    /// Dictionary window cap in bytes (0 = unlimited). Matches may
    /// only reference this many bytes back, so older output can be
    /// dropped instead of retained until the next reset.
    dict_limit: usize,
}

impl Decoder {
    /// Decoder with a dictionary window cap (`dict_size` from the
    /// coder properties; 0 means unlimited). The caller keeps `dict`
    /// trimmed to the cap via [`trim_dict`]; match distances are
    /// validated against the retained window.
    pub(crate) fn with_dict_size(props: u8, dict_size: u32) -> io::Result<Self> {
        let mut dec = Self {
            lp: 0,
            lc: 0,
            pos_states: 0,
            is_match: Vec::new(),
            is_rep: Vec::new(),
            is_rep_g0: Vec::new(),
            is_rep_g1: Vec::new(),
            is_rep_g2: Vec::new(),
            is_rep_long: Vec::new(),
            len_coder: LenCoder::default(),
            rep_len_coder: LenCoder::default(),
            literal: Vec::new(),
            dist_slots: Vec::new(),
            dist_special: Vec::new(),
            dist_align: Vec::new(),
            state: 0,
            reps: [0; 4],
            pos: 0,
            dict_limit: dict_size as usize,
        };
        dec.reset(Some(props))?;
        Ok(dec)
    }

    /// Absolute decoded position since the last dictionary reset.
    /// Used by LZMA2 when a state-reset chunk creates a fresh
    /// decoder mid-stream (dictionary continues, position too).
    pub(crate) fn resume_pos(&mut self, pos: usize) {
        self.pos = pos;
    }

    /// Advance the position without decoding (LZMA2 uncompressed
    /// chunks with no dictionary reset).
    pub(crate) fn advance_pos(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n);
    }

    fn trim_dict(&self, dict: &mut Vec<u8>) {
        trim_dict(dict, self.dict_limit);
    }

    /// Reinitialize probability/state. With `props`, also adopts new
    /// lc/lp/pb parameters (which resize the context arrays). Does
    /// not reset `pos`: a state reset keeps the dictionary and the
    /// absolute position (LZMA2 reset kinds 1-2).
    pub(crate) fn reset(&mut self, props: Option<u8>) -> io::Result<()> {
        if let Some(props) = props {
            if props >= 225 {
                return Err(invalid("7z: bad LZMA props"));
            }
            let pb = (props / 45) as usize;
            let rem = props % 45;
            let lp = (rem / 9) as u32;
            let lc = (rem % 9) as u32;
            if lc + lp > 4 {
                return Err(invalid("7z: bad LZMA lc/lp"));
            }
            self.lp = lp;
            self.lc = lc;
            self.pos_states = 1usize << pb;
        }
        self.state = 0;
        self.reps = [0; 4];
        self.is_match = vec![PROB_INIT; 12 * self.pos_states];
        self.is_rep = vec![PROB_INIT; 12];
        self.is_rep_g0 = vec![PROB_INIT; 12];
        self.is_rep_g1 = vec![PROB_INIT; 12];
        self.is_rep_g2 = vec![PROB_INIT; 12];
        self.is_rep_long = vec![PROB_INIT; 12 * self.pos_states];
        self.len_coder = LenCoder::new(self.pos_states);
        self.rep_len_coder = LenCoder::new(self.pos_states);
        let lit_ctx = 1usize << (self.lc + self.lp);
        self.literal = vec![PROB_INIT; 0x300 * lit_ctx];
        self.dist_slots = vec![PROB_INIT; 4 * 64];
        self.dist_special = vec![PROB_INIT; 124];
        self.dist_align = vec![PROB_INIT; 16];
        Ok(())
    }

    /// Decode one LZMA chunk appending exactly `unpacked_size`
    /// bytes to `sink`. `dict` is the decoder's window (output
    /// since the last dictionary reset, trimmed to the dictionary
    /// cap); it must be a different vector from `sink`.
    pub(crate) fn decode(
        &mut self,
        input: &[u8],
        unpacked_size: usize,
        dict: &mut Vec<u8>,
        sink: &mut Vec<u8>,
    ) -> io::Result<()> {
        if unpacked_size > (1usize << 31) {
            return Err(invalid("7z: LZMA unpack size implausible"));
        }
        let start_pos = self.pos;
        let mut dec = Dec::new(input)?;
        let mut end_marker = false;
        while self.pos - start_pos < unpacked_size {
            let pos_state = self.pos & (self.pos_states - 1);
            if dec.bit(&mut self.is_match[self.state * self.pos_states + pos_state])? == 0 {
                self.decode_literal(&mut dec, dict, sink)?;
                self.trim_dict(dict);
                continue;
            }
            let match_len;
            if dec.bit(&mut self.is_rep[self.state])? == 1 {
                // Rep match
                if dec.bit(&mut self.is_rep_g0[self.state])? == 0 {
                    if dec.bit(&mut self.is_rep_long[self.state * self.pos_states + pos_state])?
                        == 0
                    {
                        // Short rep: length 1, no length decoding.
                        self.state = if self.state < 7 { 9 } else { 11 };
                        match_len = 1usize;
                    } else {
                        self.state = if self.state < 7 { 8 } else { 11 };
                        match_len = self.rep_len_coder.decode(&mut dec, pos_state)? as usize + 2;
                    }
                } else {
                    let dist;
                    if dec.bit(&mut self.is_rep_g1[self.state])? == 0 {
                        dist = self.reps[1];
                    } else {
                        if dec.bit(&mut self.is_rep_g2[self.state])? == 0 {
                            dist = self.reps[2];
                        } else {
                            dist = self.reps[3];
                            self.reps[3] = self.reps[2];
                        }
                        self.reps[2] = self.reps[1];
                    }
                    self.reps[1] = self.reps[0];
                    self.reps[0] = dist;
                    self.state = if self.state < 7 { 8 } else { 11 };
                    match_len = self.rep_len_coder.decode(&mut dec, pos_state)? as usize + 2;
                }
            } else {
                // New match
                self.reps[3] = self.reps[2];
                self.reps[2] = self.reps[1];
                self.reps[1] = self.reps[0];
                let len_raw = self.len_coder.decode(&mut dec, pos_state)?;
                match_len = len_raw as usize + 2;
                self.state = if self.state < 7 { 7 } else { 10 };
                let dist_state = len_raw.min(3) as usize;
                let slot = dec.tree(&mut self.dist_slots, dist_state * 64, 6)?;
                if slot < 4 {
                    self.reps[0] = slot;
                } else {
                    let limit = (slot >> 1) - 1;
                    let mut dist = u64::from((2 | (slot & 1)) << limit);
                    if slot < 14 {
                        let idx = (slot - 4) as usize;
                        dist |= u64::from(dec.reverse_tree(
                            &mut self.dist_special,
                            DIST_SPECIAL_BASE[idx],
                            DIST_SPECIAL_LEN[idx],
                        )?);
                    } else {
                        dist |= u64::from(dec.direct_bits(limit - 4)?) << 4;
                        dist |= u64::from(dec.reverse_tree(&mut self.dist_align, 0, 16)?);
                    }
                    if dist == 0xFFFF_FFFF {
                        end_marker = true;
                        break;
                    }
                    self.reps[0] = dist as u32;
                }
            }
            let dist = self.reps[0] as usize + 1;
            if dist == 0 || dist > dict.len() {
                return Err(invalid("7z: LZMA match distance out of range"));
            }
            for _ in 0..match_len {
                if self.pos - start_pos >= unpacked_size {
                    return Err(invalid("7z: LZMA output overflow"));
                }
                let b = dict[dict.len() - dist];
                dict.push(b);
                sink.push(b);
                self.pos += 1;
            }
            self.trim_dict(dict);
        }
        if self.pos - start_pos != unpacked_size {
            let _ = end_marker;
            return Err(invalid("7z: LZMA unpack size mismatch"));
        }
        Ok(())
    }

    fn decode_literal(
        &mut self,
        dec: &mut Dec<'_>,
        dict: &mut Vec<u8>,
        sink: &mut Vec<u8>,
    ) -> io::Result<()> {
        let prev = dict.last().copied().unwrap_or(0);
        let ctx = if self.lc == 0 {
            0usize
        } else {
            usize::from(prev >> (8 - self.lc))
        } + (((self.pos as u32) & ((1u32 << self.lp) - 1)) << self.lc) as usize;
        let lit_base = ctx * 0x300;
        let mut symbol = 1u32;
        if self.state >= 7 {
            let dist = self.reps[0] as usize + 1;
            if dist > dict.len() {
                return Err(invalid("7z: LZMA matched literal distance"));
            }
            let match_byte = dict[dict.len() - dist];
            let mut matched = true;
            let mut shift = 7i32;
            while symbol < 0x100 {
                let match_bit = if matched {
                    (match_byte >> shift) & 1
                } else {
                    0
                };
                shift -= 1;
                let idx = if matched {
                    0x100 + (usize::from(match_bit) << 8) + symbol as usize
                } else {
                    symbol as usize
                };
                let bit = dec.bit(&mut self.literal[lit_base + idx])?;
                symbol = (symbol << 1) | bit;
                if matched && bit != u32::from(match_bit) {
                    matched = false;
                }
            }
        } else {
            while symbol < 0x100 {
                let bit = dec.bit(&mut self.literal[lit_base + symbol as usize])?;
                symbol = (symbol << 1) | bit;
            }
        }
        let byte = (symbol & 0xFF) as u8;
        dict.push(byte);
        sink.push(byte);
        self.pos += 1;
        self.state = if self.state < 4 {
            0
        } else if self.state < 10 {
            self.state - 3
        } else {
            self.state - 6
        };
        Ok(())
    }
}

/// Trim `dict` to the last `limit` bytes (0 = unlimited). Called
/// once the dictionary grows past `limit` by a slack margin so the
/// cost is amortized; match distances never reach further back
/// than the window, and `pos` is tracked separately.
pub(crate) fn trim_dict(dict: &mut Vec<u8>, limit: usize) {
    if limit == 0 || dict.len() <= limit.saturating_add(64 * 1024) {
        return;
    }
    let excess = dict.len() - limit;
    dict.drain(..excess);
}

/// One-shot LZMA1 decode (fresh dictionary and state).
pub(crate) fn decode_with_dict(
    input: &[u8],
    unpacked_size: usize,
    props: u8,
    dict_size: u32,
) -> io::Result<Vec<u8>> {
    let mut decoder = Decoder::with_dict_size(props, dict_size)?;
    let mut dict = Vec::new();
    let mut out = Vec::new();
    decoder.decode(input, unpacked_size, &mut dict, &mut out)?;
    Ok(out)
}

/// Raw LZMA1 stream (lc=3, lp=0, pb=2, dict=4096) of 120_000
/// patterned bytes (period 3000), produced by liblzma.
#[cfg(test)]
const LZMA1_STREAM_DICT4K: &[u8] = &[
    0x00, 0x03, 0x8a, 0x56, 0x95, 0x4c, 0xcc, 0x3e, 0xe0, 0xdb, 0x96, 0x36, 0x59, 0x94, 0xac, 0x8b,
    0xf4, 0x0a, 0x9a, 0xd6, 0x61, 0xb6, 0x84, 0xa2, 0xc5, 0x78, 0xce, 0x9f, 0x4e, 0x03, 0xe2, 0xc1,
    0x3c, 0x00, 0x57, 0x56, 0x1f, 0x91, 0x60, 0xf7, 0x86, 0x63, 0x28, 0xfa, 0x64, 0x13, 0xdc, 0xef,
    0xa0, 0x12, 0xff, 0x38, 0x67, 0xa9, 0xbb, 0xd6, 0x85, 0x44, 0x87, 0x4a, 0xa0, 0x0a, 0xd6, 0x41,
    0xcb, 0x28, 0x08, 0xeb, 0xee, 0xa8, 0x93, 0x7c, 0x51, 0x41, 0x49, 0x99, 0x5d, 0xa0, 0x3d, 0x62,
    0x7f, 0x1c, 0x44, 0x45, 0xf5, 0x07, 0x2c, 0x9e, 0xa6, 0x84, 0x3a, 0x13, 0xcd, 0x2b, 0x1b, 0x44,
    0x96, 0xaa, 0x2a, 0xb6, 0x3a, 0x00, 0xbb, 0x62, 0x2c, 0x6f, 0xe3, 0x00, 0x46, 0x84, 0xbf, 0xa0,
    0x11, 0xaa, 0xff, 0x91, 0x91, 0xd2, 0xf0, 0x95, 0xce, 0xfe, 0xeb, 0xb4, 0x1e, 0xd1, 0x9a, 0xa6,
    0x09, 0x3a, 0x80, 0x35, 0x5c, 0xa9, 0x16, 0xde, 0xd0, 0x45, 0x0e, 0x27, 0xe6, 0x2a, 0x65, 0x6d,
    0x9b, 0xea, 0xdb, 0x65, 0x73, 0x71, 0xc9, 0x3b, 0xd1, 0xbf, 0x74, 0x13, 0x60, 0x49, 0xa6, 0x80,
    0x6e, 0x77, 0x96, 0xfa, 0x11, 0x8d, 0xba, 0xf8, 0x90, 0x00, 0x07, 0x1d, 0x91, 0x47, 0x16, 0x95,
    0xe1, 0x7e, 0xbb, 0xdd, 0x07, 0x38, 0xa8, 0x0c, 0x77, 0x72, 0x4f, 0x81, 0x08, 0x14, 0xb7, 0xf2,
    0x4c, 0xde, 0xe0, 0x27, 0xa7, 0x2f, 0xf8, 0x7e, 0xa8, 0x5b, 0x24, 0x61, 0xc8, 0xe7, 0x27, 0x1b,
    0xfd, 0x80, 0x14, 0xf2, 0x8a, 0xd7, 0x29, 0xc1, 0x75, 0x9f, 0x66, 0x8c, 0x0a, 0x98, 0x72, 0x05,
    0x9d, 0x89, 0x67, 0x11, 0x01, 0xc1, 0x3d, 0xc2, 0x38, 0x9e, 0xa8, 0x9c, 0x72, 0x30, 0xfd, 0x0d,
    0x09, 0x7c, 0x09, 0x7d, 0xbe, 0x8a, 0xba, 0x15, 0x6e, 0x9e, 0x1d, 0xa6, 0x56, 0xb0, 0x9b, 0x71,
    0xd7, 0x23, 0xf6, 0xba, 0x23, 0xa7, 0x2e, 0xf3, 0xe8, 0xe8, 0x44, 0xb9, 0x8f, 0x00, 0xd8, 0x8b,
    0x35, 0x3a, 0xda, 0x9c, 0x4b, 0x3e, 0x12, 0x41, 0x2e, 0x77, 0xd4, 0xd0, 0x03, 0xe5, 0x9a, 0xdb,
    0x48, 0x98, 0x61, 0xb4, 0x95, 0xa2, 0xf3, 0x5f, 0x1d, 0xb2, 0x61, 0x33, 0x53, 0xc7, 0x4f, 0x86,
    0xc7, 0xb9, 0x0e, 0x9c, 0xe0, 0xc4, 0x0b, 0xd9, 0x07, 0x56, 0x5a, 0x65, 0x99, 0xaa, 0x18, 0x78,
    0xda, 0xac, 0xa0, 0xcc, 0x7d, 0x67, 0xef, 0xa7, 0x29, 0xc7, 0xff, 0xff, 0xd1, 0x66, 0x7f, 0x00,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (((i % 3000) * 31 + 7) % 251) as u8)
            .collect()
    }

    #[test]
    fn decode_beyond_dictionary_window() {
        // Output (120_000) is far longer than the 4096-byte
        // dictionary window plus the 64 KiB trim slack, so the
        // window is trimmed mid-stream; position tracking must
        // stay aligned or the output corrupts.
        let out = decode_with_dict(LZMA1_STREAM_DICT4K, 120_000, 0x5D, 4096).unwrap();
        assert_eq!(out, expected(120_000));
    }

    #[test]
    fn decode_beyond_window_unlimited_matches() {
        let out = decode_with_dict(LZMA1_STREAM_DICT4K, 120_000, 0x5D, 0).unwrap();
        assert_eq!(out, expected(120_000));
    }
}
