//! Branch converters and the Delta filter used by 7z folders, decode
//! direction only. Ported from the public-domain LZMA SDK / XZ Utils
//! algorithms.

use std::io;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Apply the single-stream filter `id` in place. `Ok(false)` if `id` is
/// not a filter.
pub(super) fn apply(id: &[u8], properties: &[u8], data: &mut [u8]) -> io::Result<bool> {
    let convert: fn(&mut [u8], u32) = match id {
        [0x03] => {
            let [distance] = properties else {
                return Err(invalid("7z: bad Delta properties"));
            };
            delta(data, usize::from(*distance) + 1);
            return Ok(true);
        }
        [0x04] | [0x03, 0x03, 0x01, 0x03] => x86,
        [0x05] | [0x03, 0x03, 0x02, 0x05] => powerpc,
        [0x06] | [0x03, 0x03, 0x04, 0x01] => ia64,
        [0x07] | [0x03, 0x03, 0x05, 0x01] => arm,
        [0x08] | [0x03, 0x03, 0x07, 0x01] => arm_thumb,
        [0x09] | [0x03, 0x03, 0x08, 0x05] => sparc,
        [0x0A] => arm64,
        [0x0B] => riscv,
        _ => return Ok(false),
    };
    // Optional start offset.
    let start = match properties.len() {
        0 => 0,
        4 => le32(properties),
        _ => return Err(invalid("7z: bad branch filter properties")),
    };
    convert(data, start);
    Ok(true)
}

fn delta(data: &mut [u8], distance: usize) {
    for i in distance..data.len() {
        data[i] = data[i].wrapping_add(data[i - distance]);
    }
}

/// Instruction address of offset `i`; addresses wrap at 32 bits.
fn at(start: u32, i: usize) -> u32 {
    start.wrapping_add(i as u32)
}

fn x86(data: &mut [u8], start: u32) {
    const ALLOWED: [bool; 8] = [true, true, true, false, true, false, false, false];
    const BIT_NUMBER: [u32; 8] = [0, 1, 2, 2, 3, 3, 3, 3];
    let is_msb = |byte: u8| byte == 0 || byte == 0xFF;
    let mut mask = 0u32;
    let mut previous = start.wrapping_sub(5);
    let mut i = 0;
    while i + 5 <= data.len() {
        if data[i] & 0xFE != 0xE8 {
            i += 1;
            continue;
        }
        let offset = at(start, i).wrapping_sub(previous);
        previous = at(start, i);
        if offset > 5 {
            mask = 0;
        } else {
            for _ in 0..offset {
                mask = (mask & 0x77) << 1;
            }
        }
        let top = data[i + 4];
        if is_msb(top) && ALLOWED[((mask >> 1) & 7) as usize] && (mask >> 1) < 0x10 {
            let mut source = le32(&data[i + 1..]);
            let destination = loop {
                let destination = source.wrapping_sub(at(start, i).wrapping_add(5));
                if mask == 0 {
                    break destination;
                }
                let bit = BIT_NUMBER[(mask >> 1) as usize];
                if !is_msb((destination >> (24 - bit * 8)) as u8) {
                    break destination;
                }
                source = destination ^ ((1u64 << (32 - bit * 8)) - 1) as u32;
            };
            data[i + 1..i + 4].copy_from_slice(&destination.to_le_bytes()[..3]);
            data[i + 4] = if destination & 0x0100_0000 == 0 {
                0
            } else {
                0xFF
            };
            i += 5;
            mask = 0;
        } else {
            i += 1;
            mask |= 1;
            if is_msb(top) {
                mask |= 0x10;
            }
        }
    }
}

fn arm(data: &mut [u8], start: u32) {
    for (index, word) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if word[3] != 0xEB {
            continue;
        }
        let source = (le32(word) & 0x00FF_FFFF) << 2;
        let destination = source.wrapping_sub(at(start, index * 4).wrapping_add(8)) >> 2;
        word[..3].copy_from_slice(&destination.to_le_bytes()[..3]);
    }
}

fn arm_thumb(data: &mut [u8], start: u32) {
    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i + 1] & 0xF8 == 0xF0 && data[i + 3] & 0xF8 == 0xF8 {
            let source = ((u32::from(data[i + 1] & 7) << 19)
                | (u32::from(data[i]) << 11)
                | (u32::from(data[i + 3] & 7) << 8)
                | u32::from(data[i + 2]))
                << 1;
            let destination = source.wrapping_sub(at(start, i).wrapping_add(4)) >> 1;
            data[i + 1] = 0xF0 | ((destination >> 19) & 7) as u8;
            data[i] = (destination >> 11) as u8;
            data[i + 3] = 0xF8 | ((destination >> 8) & 7) as u8;
            data[i + 2] = destination as u8;
            i += 2;
        }
        i += 2;
    }
}

fn powerpc(data: &mut [u8], start: u32) {
    for (index, word) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if word[0] >> 2 != 0x12 || word[3] & 3 != 1 {
            continue;
        }
        let source = be32(word) & 0x03FF_FFFC;
        let destination = source.wrapping_sub(at(start, index * 4));
        let patched = 0x4800_0001 | (destination & 0x03FF_FFFC);
        word.copy_from_slice(&patched.to_be_bytes());
    }
}

fn sparc(data: &mut [u8], start: u32) {
    for (index, word) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let call =
            (word[0] == 0x40 && word[1] & 0xC0 == 0) || (word[0] == 0x7F && word[1] & 0xC0 == 0xC0);
        if !call {
            continue;
        }
        let source = be32(word) << 2;
        let destination = source.wrapping_sub(at(start, index * 4)) >> 2;
        let sign = 0u32.wrapping_sub((destination >> 22) & 1);
        let patched = ((sign << 22) & 0x3FFF_FFFF) | (destination & 0x3F_FFFF) | 0x4000_0000;
        word.copy_from_slice(&patched.to_be_bytes());
    }
}

fn ia64(data: &mut [u8], start: u32) {
    const BRANCH: [u8; 32] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 6, 6, 0, 0, 7, 7, 4, 4, 0, 0, 4, 4,
        0, 0,
    ];
    for (index, bundle) in data.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let slots = BRANCH[usize::from(bundle[0] & 0x1F)];
        for slot in 0..3usize {
            if (slots >> slot) & 1 == 0 {
                continue;
            }
            let bit = 5 + 41 * slot;
            let (byte, shift) = (bit >> 3, bit & 7);
            let mut raw = [0u8; 8];
            raw[..6].copy_from_slice(&bundle[byte..byte + 6]);
            let instruction = u64::from_le_bytes(raw);
            let mut normal = instruction >> shift;
            if (normal >> 37) & 0xF != 5 || (normal >> 9) & 7 != 0 {
                continue;
            }
            let mut source = ((normal >> 13) & 0xF_FFFF) as u32;
            source |= (((normal >> 36) & 1) as u32) << 20;
            let destination = (source << 4).wrapping_sub(at(start, index * 16)) >> 4;
            normal &= !(0x8F_FFFF_u64 << 13);
            normal |= u64::from(destination & 0xF_FFFF) << 13;
            normal |= u64::from(destination & 0x10_0000) << (36 - 20);
            let patched = (instruction & ((1 << shift) - 1)) | (normal << shift);
            bundle[byte..byte + 6].copy_from_slice(&patched.to_le_bytes()[..6]);
        }
    }
}

fn arm64(data: &mut [u8], start: u32) {
    for (index, word) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let pc = at(start, index * 4);
        let mut instruction = le32(word);
        if instruction >> 26 == 0x25 {
            // BL
            let destination = instruction.wrapping_sub(pc >> 2);
            instruction = 0x9400_0000 | (destination & 0x03FF_FFFF);
        } else if instruction & 0x9F00_0000 == 0x9000_0000 {
            // ADRP
            let source = ((instruction >> 29) & 3) | ((instruction >> 3) & 0x001F_FFFC);
            if source.wrapping_add(0x0002_0000) & 0x001C_0000 != 0 {
                continue;
            }
            let destination = source.wrapping_sub(pc >> 12);
            instruction &= 0x9000_001F;
            instruction |= (destination & 3) << 29;
            instruction |= (destination & 0x0003_FFFC) << 3;
            instruction |= 0u32.wrapping_sub(destination & 0x0002_0000) & 0x00E0_0000;
        } else {
            continue;
        }
        word.copy_from_slice(&instruction.to_le_bytes());
    }
}

/// RISC-V `JAL` and `AUIPC` pairs (7-Zip 24+, XZ Utils 5.6+).
fn riscv(data: &mut [u8], start: u32) {
    let Some(last) = data.len().checked_sub(8) else {
        return;
    };
    let mut i = 0;
    while i <= last {
        let mut instruction = u32::from(data[i]);
        if instruction == 0xEF {
            // JAL
            let b1 = u32::from(data[i + 1]);
            if b1 & 0x0D == 0 {
                let (b2, b3) = (u32::from(data[i + 2]), u32::from(data[i + 3]));
                let address =
                    (((b1 & 0xF0) << 13) | (b2 << 9) | (b3 << 1)).wrapping_sub(at(start, i));
                data[i + 1] = ((b1 & 0x0F) | ((address >> 8) & 0xF0)) as u8;
                data[i + 2] = (((address >> 16) & 0x0F)
                    | ((address >> 7) & 0x10)
                    | ((address << 4) & 0xE0)) as u8;
                data[i + 3] = (((address >> 4) & 0x7F) | ((address >> 13) & 0x80)) as u8;
                i += 2;
            }
        } else if instruction & 0x7F == 0x17 {
            // AUIPC
            instruction = le32(&data[i..]);
            let second;
            if instruction & 0xE80 != 0 {
                let next = le32(&data[i + 4..]);
                if ((instruction << 8) ^ next.wrapping_sub(3)) & 0xF_8003 != 0 {
                    i += 6;
                    continue;
                }
                second = (instruction & 0xFFFF_F000).wrapping_add(next >> 20);
                instruction = 0x17 | (2 << 7) | (next << 12);
            } else {
                // The encoder's escaped form, with rd = x0 or x2.
                let source_register = instruction >> 27;
                if instruction.wrapping_sub(0x3117) << 18 >= source_register & 0x1D {
                    i += 4;
                    continue;
                }
                let address = be32(&data[i + 4..]).wrapping_sub(at(start, i));
                second = (instruction >> 12) | (address << 20);
                instruction =
                    0x17 | (source_register << 7) | (address.wrapping_add(0x800) & 0xFFFF_F000);
            }
            data[i..i + 4].copy_from_slice(&instruction.to_le_bytes());
            data[i + 4..i + 8].copy_from_slice(&second.to_le_bytes());
            i += 6;
        }
        i += 2;
    }
}

/// BCJ2: join the main, CALL, JUMP and range-coder streams into
/// `size` bytes of x86 code.
pub(super) fn bcj2(
    main: &[u8],
    call: &[u8],
    jump: &[u8],
    range_stream: &[u8],
    size: usize,
) -> io::Result<Vec<u8>> {
    const TOP: u32 = 1 << 24;
    fn next(stream: &mut std::slice::Iter<'_, u8>) -> io::Result<u8> {
        stream
            .next()
            .copied()
            .ok_or_else(|| invalid("7z: truncated BCJ2 stream"))
    }
    let mut rc = range_stream.iter();
    let (mut range, mut code) = (u32::MAX, 0u32);
    for _ in 0..5 {
        code = (code << 8) | u32::from(next(&mut rc)?);
    }
    let mut probabilities = [1024u32; 258];
    let (mut main, mut call, mut jump) = (main.iter(), call.iter(), jump.iter());
    // Grown as data arrives, so a false declared size cannot force a
    // huge allocation up front.
    let mut out = Vec::new();
    let mut previous = 0u8;
    while out.len() < size {
        let byte = next(&mut main)?;
        out.push(byte);
        let branch = byte & 0xFE == 0xE8 || (previous == 0x0F && byte & 0xF0 == 0x80);
        if !branch {
            previous = byte;
            continue;
        }
        if out.len() == size {
            break;
        }
        let index = match byte {
            0xE8 => usize::from(previous),
            0xE9 => 256,
            _ => 257,
        };
        let probability = &mut probabilities[index];
        let bound = (range >> 11) * *probability;
        let taken = code >= bound;
        if taken {
            range -= bound;
            code -= bound;
            *probability -= *probability >> 5;
        } else {
            range = bound;
            *probability += (2048 - *probability) >> 5;
        }
        if range < TOP {
            range <<= 8;
            code = (code << 8) | u32::from(next(&mut rc)?);
        }
        if !taken {
            previous = byte;
            continue;
        }
        let source = if byte == 0xE8 { &mut call } else { &mut jump };
        let mut address = [0u8; 4];
        for slot in &mut address {
            *slot = next(source)?;
        }
        let destination =
            u32::from_be_bytes(address).wrapping_sub((out.len() as u32).wrapping_add(4));
        let bytes = destination.to_le_bytes();
        let room = (size - out.len()).min(4);
        out.extend_from_slice(&bytes[..room]);
        previous = bytes[3];
    }
    Ok(out)
}
