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
