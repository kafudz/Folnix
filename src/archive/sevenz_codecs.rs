//! 7z coders backed by external pure-Rust crates, and AES-256
//! decryption. Every decompressor produces exactly the declared size
//! or fails.

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io, io::Read};

pub(super) const AES_ID: &[u8] = &[0x06, 0xF1, 0x07, 0x01];
pub(super) const DEFLATE_ID: &[u8] = &[0x04, 0x01, 0x08];
pub(super) const BZIP2_ID: &[u8] = &[0x04, 0x02, 0x02];
pub(super) const PPMD_ID: &[u8] = &[0x03, 0x04, 0x01];
/// Zstandard as written by 7-Zip-zstd, NanaZip and py7zr.
pub(super) const ZSTD_ID: &[u8] = &[0x04, 0xF7, 0x11, 0x01];

/// 7-Zip writes 19; the format's tools cap it at 24. A crafted header
/// asking for more would only burn CPU.
const MAX_CYCLES_POWER: u8 = 24;
/// Distinct salts an archive may use (each costs one key derivation).
const MAX_KEYS: usize = 64;
/// 7-Zip's `-mx9` uses 192 MiB.
const MAX_PPMD_MEMORY: u32 = 256 * 1024 * 1024;

const PASSWORD_REQUIRED: &str = "archive is encrypted: a password is required";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(super) fn password_required() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, PASSWORD_REQUIRED)
}

/// The archive password and the keys derived from it so far.
pub(super) struct Keys {
    /// UTF-16LE, as the key derivation consumes it.
    password: Option<Vec<u8>>,
    derived: HashMap<(u8, Vec<u8>), [u8; 32]>,
}

impl Keys {
    pub(super) fn new(password: Option<&str>) -> Self {
        Self {
            password: password.map(|p| p.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            derived: HashMap::new(),
        }
    }

    fn key(&mut self, power: u8, salt: &[u8]) -> io::Result<[u8; 32]> {
        let password = self.password.as_deref().ok_or_else(password_required)?;
        if let Some(key) = self.derived.get(&(power, salt.to_vec())) {
            return Ok(*key);
        }
        if self.derived.len() >= MAX_KEYS {
            return Err(invalid("7z: too many encryption salts"));
        }
        let mut key = [0u8; 32];
        if power == 0x3F {
            for (slot, byte) in key.iter_mut().zip(salt.iter().chain(password)) {
                *slot = *byte;
            }
        } else if power <= MAX_CYCLES_POWER {
            let mut hash = Sha256::new();
            for round in 0..1u64 << power {
                hash.update(salt);
                hash.update(password);
                hash.update(round.to_le_bytes());
            }
            key.copy_from_slice(&hash.finalize());
        } else {
            return Err(invalid("7z: implausible key derivation cost"));
        }
        self.derived.insert((power, salt.to_vec()), key);
        Ok(key)
    }
}

/// AES-256-CBC. The plaintext was zero-padded to the block size, so it
/// is truncated to `size`.
pub(super) fn decrypt(
    mut data: Vec<u8>,
    properties: &[u8],
    keys: &mut Keys,
    size: usize,
) -> io::Result<Vec<u8>> {
    let bad = || invalid("7z: bad encryption properties");
    let first = *properties.first().ok_or_else(bad)?;
    let power = first & 0x3F;
    let (mut salt_len, mut iv_len, mut at) = (0, 0, 1);
    if first & 0xC0 != 0 {
        let second = *properties.get(1).ok_or_else(bad)?;
        salt_len = usize::from((first >> 7) + (second >> 4));
        iv_len = usize::from(((first >> 6) & 1) + (second & 0x0F));
        at = 2;
    }
    let salt = properties.get(at..at + salt_len).ok_or_else(bad)?;
    let stored_iv = properties
        .get(at + salt_len..at + salt_len + iv_len)
        .ok_or_else(bad)?;
    let mut iv = [0u8; 16];
    iv.get_mut(..iv_len)
        .ok_or_else(bad)?
        .copy_from_slice(stored_iv);
    if !data.len().is_multiple_of(16) || size > data.len() {
        return Err(invalid("7z: bad encrypted stream length"));
    }
    let key = keys.key(power, salt)?;
    cbc::Decryptor::<aes::Aes256>::new(&key.into(), &iv.into())
        .decrypt_padded_mut::<NoPadding>(&mut data)
        .map_err(|_| invalid("7z: decryption failed"))?;
    data.truncate(size);
    Ok(data)
}

/// Read exactly `size` bytes, without trusting `size` for the initial
/// allocation.
fn read_sized(reader: impl Read, size: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    reader.take(size as u64).read_to_end(&mut out)?;
    Ok(out)
}

pub(super) fn deflate(input: &[u8], size: usize) -> io::Result<Vec<u8>> {
    read_sized(flate2::read::DeflateDecoder::new(input), size)
}

pub(super) fn bzip2(input: &[u8], size: usize) -> io::Result<Vec<u8>> {
    read_sized(bzip2::read::MultiBzDecoder::new(input), size)
}

pub(super) fn ppmd(input: &[u8], properties: &[u8], size: usize) -> io::Result<Vec<u8>> {
    let &[order, a, b, c, d] = properties else {
        return Err(invalid("7z: bad PPMd properties"));
    };
    let memory = u32::from_le_bytes([a, b, c, d]);
    if memory > MAX_PPMD_MEMORY {
        return Err(invalid("7z: PPMd memory size is too large"));
    }
    let decoder = ppmd_rust::Ppmd7Decoder::new(input, u32::from(order), memory)
        .map_err(|_| invalid("7z: bad PPMd stream"))?;
    read_sized(decoder, size)
}

pub(super) fn zstd(mut input: &[u8], size: usize) -> io::Result<Vec<u8>> {
    use ruzstd::decoding::{errors, StreamingDecoder};
    let mut out = Vec::new();
    // Multi-threaded compressors write several frames, and skippable
    // ones between them.
    while !input.is_empty() && out.len() < size {
        match StreamingDecoder::new(&mut input) {
            Ok(decoder) => {
                let room = (size - out.len()) as u64;
                decoder.take(room).read_to_end(&mut out)?;
            }
            Err(errors::FrameDecoderError::ReadFrameHeaderError(
                errors::ReadFrameHeaderError::SkipFrame { length, .. },
            )) => {
                input = input
                    .get(length as usize..)
                    .ok_or_else(|| invalid("7z: truncated Zstandard stream"))?;
            }
            Err(_) => return Err(invalid("7z: bad Zstandard stream")),
        }
    }
    Ok(out)
}
