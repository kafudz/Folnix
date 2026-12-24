//! Minimal in-tree 7z reader/writer (replaces the unmaintained
//! sevenz-rust crate; RUSTSEC-2026-0245/0246).
//!
//! Supported: unencrypted archives, plain and encoded headers, folders
//! of chained Copy / LZMA / LZMA2 coders with the Delta, BCJ (x86, ARM,
//! ARM-Thumb, ARM64, PowerPC, IA-64, SPARC, RISC-V) and BCJ2 filters,
//! Deflate, BZip2, PPMd, Zstandard and AES-256 encryption (data and
//! headers). Other coders are rejected as invalid data. CRCs are
//! verified on read and write; the caller (`super::sevenz`) owns all
//! path/budget validation.
use super::sevenz_codecs::{self as codecs, Keys};
use super::sevenz_filters;
use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

pub(super) const SIGNATURE: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// Header/stream tags (7zFormat.txt).
const K_END: u8 = 0x00;
const K_HEADER: u8 = 0x01;
const K_MAIN_STREAMS_INFO: u8 = 0x04;
const K_FILES_INFO: u8 = 0x05;
const K_PACK_INFO: u8 = 0x06;
const K_UNPACK_INFO: u8 = 0x07;
const K_SUB_STREAMS_INFO: u8 = 0x08;
const K_SIZE: u8 = 0x09;
const K_CRC: u8 = 0x0A;
const K_FOLDER: u8 = 0x0B;
const K_CODERS_UNPACK_SIZE: u8 = 0x0C;
const K_ENCODED_HEADER: u8 = 0x17;
const K_NUM_UNPACK_STREAM: u8 = 0x0D;
const K_EMPTY_STREAM: u8 = 0x0E;
const K_EMPTY_FILE: u8 = 0x0F;
const K_ANTI: u8 = 0x10;
const K_NAME: u8 = 0x11;
// 0x12/0x13/0x14 are kCTime/kATime/kMTime (skipped), 0x15 kWinAttributes.
const K_ATTRIBUTES: u8 = 0x15;
const K_DUMMY: u8 = 0x19;

const COPY_ID: &[u8] = &[0x00];

struct R<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> R<'a> {
    fn byte(&mut self) -> io::Result<u8> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| invalid("unexpected end of 7z header"))?;
        self.pos += 1;
        Ok(b)
    }
    fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| invalid("7z header overflow"))?;
        let s = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| invalid("unexpected end of 7z header"))?;
        self.pos = end;
        Ok(s)
    }
    /// 7z variable-length integer: leading 1-bits in the first byte
    /// count the following bytes; the remaining bits are the most
    /// significant bits, extra bytes follow little-endian.
    fn u64v(&mut self) -> io::Result<u64> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut extra = 0u32;
        let mut mask = 0x80u8;
        while first & mask != 0 {
            extra += 1;
            mask >>= 1;
            if extra > 8 {
                return Err(invalid("7z variable-length integer too long"));
            }
        }
        // Trailing bytes are little-endian: the first one is the
        // least significant byte of the value.
        // With 7 or 8 extra bytes the first byte carries no value bits.
        let mut value = if extra >= 7 {
            0
        } else {
            u64::from(first & (0xFFu8 >> (extra + 1))) << (8 * extra)
        };
        for i in 0..extra {
            value |= u64::from(self.byte()?) << (8 * i);
        }
        Ok(value)
    }
    fn boolvec(&mut self, n: usize) -> io::Result<Vec<bool>> {
        if self.byte()? != 0 {
            return Ok(vec![true; n]);
        }
        let mut out = Vec::with_capacity(n);
        let mut byte = 0u8;
        for i in 0..n {
            if i % 8 == 0 {
                byte = self.byte()?;
            }
            out.push(byte & (1 << (7 - (i % 8))) != 0);
        }
        Ok(out)
    }
    fn crc_list(&mut self, n: usize) -> io::Result<Vec<Option<u32>>> {
        let defined = self.boolvec(n)?;
        let mut out = Vec::with_capacity(n);
        for d in defined {
            if d {
                let b = self.bytes(4)?;
                out.push(Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
            } else {
                out.push(None);
            }
        }
        Ok(out)
    }
    fn utf16_string(&mut self) -> io::Result<String> {
        let mut units = Vec::new();
        loop {
            let b = self.bytes(2)?;
            let u = u16::from_le_bytes([b[0], b[1]]);
            if u == 0 {
                break;
            }
            units.push(u);
            if units.len() > 1_000_000 {
                return Err(invalid("7z file name too long"));
            }
        }
        Ok(String::from_utf16_lossy(&units))
    }
}

/// Bits (MSB first) from a property data slice.
fn bits_from(data: &[u8], n: usize) -> Vec<bool> {
    (0..n)
        .map(|i| data.get(i / 8).copied().unwrap_or(0) & (1 << (7 - (i % 8))) != 0)
        .collect()
}

fn write_u64v(out: &mut Vec<u8>, value: u64) {
    if value < 0x80 {
        out.push(value as u8);
        return;
    }
    // The first byte carries (7 - extra) payload bits, each extra
    // byte 8 more, so capacity is 7*extra+7 bits.
    let bits = 64 - value.leading_zeros();
    let extra = ((bits - 1) / 7).clamp(1, 8);
    let marker: u8 = (!0u8) << (8 - extra);
    let high = if extra >= 8 {
        0
    } else {
        (value >> (8 * extra)) as u8
    };
    let high_mask = if extra >= 8 { 0 } else { 0xFFu8 >> (extra + 1) };
    out.push(marker | (high & high_mask));
    for i in 0..extra {
        out.push((value >> (8 * i)) as u8);
    }
}

const BCJ2_ID: &[u8] = &[0x03, 0x03, 0x01, 0x1B];
/// More than any real method chain (BCJ2 plus three compressors is 4).
const MAX_CODERS: usize = 8;

struct Coder {
    id: Vec<u8>,
    properties: Vec<u8>,
    inputs: usize,
}

struct Folder {
    coders: Vec<Coder>,
    /// (input stream index, index of the coder feeding it).
    binds: Vec<(usize, usize)>,
    /// Input stream indices fed by packed streams, in file order.
    packed_inputs: Vec<usize>,
    /// Output size of each coder.
    unpack_sizes: Vec<u64>,
    /// The coder producing the folder's output, and that output's size.
    main_coder: usize,
    unpack_size: u64,
    unpack_crc: Option<u32>,
    /// Size and CRC of each packed stream.
    packed: Vec<(u64, Option<u32>)>,
}

impl Folder {
    fn is_encrypted(&self) -> bool {
        self.coders.iter().any(|coder| coder.id == codecs::AES_ID)
    }

    /// A wrong password only shows up as garbage further down the
    /// chain, so say so.
    fn explain(&self, error: io::Error) -> io::Error {
        if self.is_encrypted() && error.kind() != io::ErrorKind::PermissionDenied {
            invalid(format!("wrong password or damaged archive ({error})"))
        } else {
            error
        }
    }

    fn packed_size(&self) -> io::Result<u64> {
        self.packed
            .iter()
            .try_fold(0u64, |total, (size, _)| total.checked_add(*size))
            .ok_or_else(|| invalid("7z: packed stream offset overflow"))
    }
}

pub(super) struct Entry {
    pub name: String,
    pub is_dir: bool,
    /// Anti items are deletion markers, not files to create.
    pub anti: bool,
    pub size: u64,
    pub crc: Option<u32>,
    pub folder_index: Option<usize>,
}

pub(super) struct ArchiveInfo {
    pub entries: Vec<Entry>,
    folders: Vec<Folder>,
    data_offset: u64,
}

/// Parse one folder's coders, bind pairs and packed stream indices.
fn parse_folder(r: &mut R<'_>) -> io::Result<Folder> {
    let coder_count = r.u64v()? as usize;
    if coder_count == 0 || coder_count > MAX_CODERS {
        return Err(invalid("7z: implausible coder count"));
    }
    let mut coders = Vec::with_capacity(coder_count);
    for _ in 0..coder_count {
        let main = r.byte()?;
        let has_props = main & 0x20 != 0;
        let is_complex = main & 0x10 != 0;
        let id_len = usize::from(main & 0x0F);
        if main & 0x80 != 0 {
            return Err(invalid("7z: alternative coder methods are not supported"));
        }
        // Copy may be written with an empty id.
        let id = if id_len == 0 {
            COPY_ID.to_vec()
        } else {
            r.bytes(id_len)?.to_vec()
        };
        let (inputs, outputs) = if is_complex {
            (r.u64v()?, r.u64v()?)
        } else {
            (1, 1)
        };
        let expected_inputs = if id == BCJ2_ID { 4 } else { 1 };
        if inputs != expected_inputs || outputs != 1 {
            return Err(invalid("7z: unsupported coder stream layout"));
        }
        let properties = if has_props {
            let n = r.u64v()? as usize;
            if n > 4096 {
                return Err(invalid("7z: coder properties too large"));
            }
            r.bytes(n)?.to_vec()
        } else {
            Vec::new()
        };
        coders.push(Coder {
            id,
            properties,
            inputs: expected_inputs as usize,
        });
    }
    let input_count: usize = coders.iter().map(|coder| coder.inputs).sum();
    let mut bound_inputs = vec![false; input_count];
    let mut bound_outputs = vec![false; coder_count];
    let mut binds = Vec::with_capacity(coder_count - 1);
    for _ in 1..coder_count {
        let input = r.u64v()? as usize;
        let output = r.u64v()? as usize;
        if input >= input_count
            || output >= coder_count
            || std::mem::replace(&mut bound_inputs[input], true)
            || std::mem::replace(&mut bound_outputs[output], true)
        {
            return Err(invalid("7z: invalid coder bind pair"));
        }
        binds.push((input, output));
    }
    // coder_count - 1 distinct outputs are bound, so exactly one is not.
    let main_coder = bound_outputs
        .iter()
        .position(|bound| !bound)
        .ok_or_else(|| invalid("7z: folder has no output"))?;
    let packed_count = input_count - binds.len();
    let packed_inputs = if packed_count == 1 {
        bound_inputs
            .iter()
            .position(|bound| !bound)
            .into_iter()
            .collect()
    } else {
        let mut indices = Vec::with_capacity(packed_count);
        for _ in 0..packed_count {
            let input = r.u64v()? as usize;
            if input >= input_count || std::mem::replace(&mut bound_inputs[input], true) {
                return Err(invalid("7z: invalid packed stream index"));
            }
            indices.push(input);
        }
        indices
    };
    Ok(Folder {
        coders,
        binds,
        packed_inputs,
        unpack_sizes: Vec::new(),
        main_coder,
        unpack_size: 0,
        unpack_crc: None,
        packed: Vec::new(),
    })
}

struct StreamInfo {
    pack_pos: u64,
    folders: Vec<Folder>,
    /// Flattened substreams: (folder index, unpacked size, CRC if known).
    substreams: Vec<(usize, u64, Option<u32>)>,
}

/// Parse PackInfo+UnpackInfo+SubStreamsInfo starting at the first
/// tag byte. Consumes the stream-info terminating kEnd.
fn parse_stream_info(r: &mut R<'_>) -> io::Result<StreamInfo> {
    let mut pack_pos: u64 = 0;
    let mut pack_sizes: Vec<u64> = Vec::new();
    let mut pack_crcs: Vec<Option<u32>> = Vec::new();
    let mut folders: Vec<Folder> = Vec::new();
    let mut sub_nums: Vec<usize> = Vec::new();
    let mut sub_prefix_sizes: Vec<Vec<u64>> = Vec::new();
    let mut has_sub_sizes = false;
    let mut sub_crc_digests: Vec<Option<u32>> = Vec::new();
    let mut has_sub_crcs = false;
    loop {
        match r.byte()? {
            K_END => break,
            K_PACK_INFO => {
                pack_pos = r.u64v()?;
                let num = r.u64v()? as usize;
                if num > 1_000_000 {
                    return Err(invalid("7z: implausible pack stream count"));
                }
                pack_sizes = vec![0; num];
                loop {
                    match r.byte()? {
                        K_END => break,
                        K_SIZE => {
                            for slot in &mut pack_sizes {
                                *slot = r.u64v()?;
                            }
                        }
                        K_CRC => pack_crcs = r.crc_list(num)?,
                        other => {
                            return Err(invalid(format!("7z: unknown PackInfo tag {other:#x}")))
                        }
                    }
                }
            }
            K_UNPACK_INFO => {
                // kFolder, NumFolders, External, Folders...
                if r.byte()? != K_FOLDER {
                    return Err(invalid("7z: malformed UnpackInfo"));
                }
                let folder_count = r.u64v()? as usize;
                if folder_count > 1_000_000 {
                    return Err(invalid("7z: implausible folder count"));
                }
                if r.byte()? != 0 {
                    return Err(invalid("7z: external folders are not supported"));
                }
                for _ in 0..folder_count {
                    folders.push(parse_folder(r)?);
                }
                if r.byte()? != K_CODERS_UNPACK_SIZE {
                    return Err(invalid("7z: missing CodersUnpackSize"));
                }
                for folder in &mut folders {
                    for _ in 0..folder.coders.len() {
                        folder.unpack_sizes.push(r.u64v()?);
                    }
                    folder.unpack_size = folder.unpack_sizes[folder.main_coder];
                }
                loop {
                    match r.byte()? {
                        K_END => break,
                        K_CRC => {
                            let crcs = r.crc_list(folder_count)?;
                            for (folder, crc) in folders.iter_mut().zip(crcs) {
                                folder.unpack_crc = crc;
                            }
                        }
                        other => {
                            return Err(invalid(format!("7z: unknown UnpackInfo tag {other:#x}")))
                        }
                    }
                }
            }
            K_SUB_STREAMS_INFO => {
                sub_nums = vec![1; folders.len()];
                loop {
                    match r.byte()? {
                        K_END => break,
                        K_NUM_UNPACK_STREAM => {
                            for slot in &mut sub_nums {
                                let n = r.u64v()?;
                                if n == 0 || n > 1_000_000 {
                                    return Err(invalid("7z: implausible substream count"));
                                }
                                *slot = n as usize;
                            }
                        }
                        K_SIZE => {
                            has_sub_sizes = true;
                            sub_prefix_sizes = Vec::with_capacity(folders.len());
                            for &count in &sub_nums {
                                let mut sizes = Vec::with_capacity(count.saturating_sub(1));
                                for _ in 1..count {
                                    sizes.push(r.u64v()?);
                                }
                                sub_prefix_sizes.push(sizes);
                            }
                        }
                        K_CRC => {
                            // Digests for streams with unknown CRC: every
                            // substream except a folder's only substream
                            // when the folder CRC is defined.
                            has_sub_crcs = true;
                            let unknown: usize = folders
                                .iter()
                                .zip(&sub_nums)
                                .map(|(f, &n)| {
                                    if n == 1 && f.unpack_crc.is_some() {
                                        0
                                    } else {
                                        n
                                    }
                                })
                                .sum();
                            sub_crc_digests = r.crc_list(unknown)?;
                        }
                        other => {
                            return Err(invalid(format!(
                                "7z: unknown SubStreamsInfo tag {other:#x}"
                            )))
                        }
                    }
                }
            }
            other => return Err(invalid(format!("7z: unknown StreamInfo tag {other:#x}"))),
        }
    }
    let needed: usize = folders.iter().map(|f| f.packed_inputs.len()).sum();
    if !folders.is_empty() && pack_sizes.len() != needed {
        return Err(invalid("7z: packed stream count does not match folders"));
    }
    let mut next = 0;
    for folder in &mut folders {
        let count = folder.packed_inputs.len();
        for (index, &size) in pack_sizes.iter().enumerate().skip(next).take(count) {
            folder
                .packed
                .push((size, pack_crcs.get(index).copied().flatten()));
        }
        next += folder.packed_inputs.len();
    }
    if sub_nums.is_empty() {
        sub_nums = vec![1; folders.len()];
    }
    // Flatten substreams with sizes and CRCs.
    let total_unknown: usize = folders
        .iter()
        .zip(&sub_nums)
        .map(|(f, &n)| {
            if n == 1 && f.unpack_crc.is_some() {
                0
            } else {
                n
            }
        })
        .sum();
    if has_sub_crcs && sub_crc_digests.len() != total_unknown {
        return Err(invalid("7z: substream CRC count mismatch"));
    }
    let mut digest_iter = sub_crc_digests.into_iter();
    let mut substreams: Vec<(usize, u64, Option<u32>)> = Vec::new();
    for (fi, folder) in folders.iter().enumerate() {
        let count = sub_nums[fi];
        let prefixes: &[u64] = if has_sub_sizes {
            &sub_prefix_sizes[fi]
        } else if count == 1 {
            &[]
        } else {
            return Err(invalid(
                "7z: multiple substreams without SubStreamsInfo sizes",
            ));
        };
        let prefix_sum: u64 = prefixes.iter().sum();
        if prefix_sum > folder.unpack_size {
            return Err(invalid("7z: substream sizes exceed folder size"));
        }
        let mut sizes: Vec<u64> = prefixes.to_vec();
        sizes.push(folder.unpack_size - prefix_sum);
        for &size in &sizes {
            let crc = if count == 1 && folder.unpack_crc.is_some() {
                folder.unpack_crc
            } else {
                digest_iter.next().unwrap_or(None)
            };
            substreams.push((fi, size, crc));
        }
    }
    Ok(StreamInfo {
        pack_pos,
        folders,
        substreams,
    })
}

fn parse_files_info(
    r: &mut R<'_>,
    num_files: usize,
    stream: &StreamInfo,
) -> io::Result<Vec<Entry>> {
    let mut names: Vec<String> = Vec::new();
    let mut empty_stream = vec![false; num_files];
    let mut empty_file_bits: Vec<u8> = Vec::new();
    let mut anti_bits: Vec<u8> = Vec::new();
    let mut attributes: Vec<Option<u32>> = vec![None; num_files];
    let mut seen_names = false;
    loop {
        let tag = r.byte()?;
        if tag == K_END {
            break;
        }
        let size = r.u64v()? as usize;
        let data = r.bytes(size)?.to_vec();
        match tag {
            K_NAME => {
                let mut sr = R {
                    data: &data,
                    pos: 0,
                };
                if sr.byte()? != 0 {
                    return Err(invalid("7z: external names are not supported"));
                }
                for _ in 0..num_files {
                    names.push(sr.utf16_string()?);
                }
                seen_names = true;
            }
            K_EMPTY_STREAM => {
                empty_stream = bits_from(&data, num_files);
            }
            K_EMPTY_FILE => empty_file_bits = data,
            K_ANTI => anti_bits = data,
            // kCTime/kATime/kMTime and kDummy: not needed for extraction.
            0x12..=0x14 | K_DUMMY => {}
            K_ATTRIBUTES => {
                let mut sr = R {
                    data: &data,
                    pos: 0,
                };
                let defined = sr.boolvec(num_files)?;
                if sr.byte()? != 0 {
                    return Err(invalid("7z: external attributes are not supported"));
                }
                for (i, d) in defined.iter().enumerate() {
                    if *d {
                        let b = sr.bytes(4)?;
                        attributes[i] = Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                    }
                }
            }
            0x16 => {} // kComment
            other => return Err(invalid(format!("7z: unknown FilesInfo tag {other:#x}"))),
        }
    }
    if !seen_names {
        return Err(invalid("7z: FilesInfo without names"));
    }
    // kEmptyFile/kAnti bits are over the empty-stream entries only.
    let empty_indices: Vec<usize> = (0..num_files).filter(|&i| empty_stream[i]).collect();
    let empty_flags = if empty_file_bits.is_empty() {
        vec![false; empty_indices.len()]
    } else {
        bits_from(&empty_file_bits, empty_indices.len())
    };
    let anti_flags = if anti_bits.is_empty() {
        vec![false; empty_indices.len()]
    } else {
        bits_from(&anti_bits, empty_indices.len())
    };
    let _ = empty_flags; // empty regular files need no special handling
    let mut anti = vec![false; num_files];
    for (k, &idx) in empty_indices.iter().enumerate() {
        anti[idx] = anti_flags.get(k).copied().unwrap_or(false);
    }
    // Files with streams map 1:1 onto substreams, in order.
    let streamed: Vec<usize> = (0..num_files)
        .filter(|&i| !empty_stream[i] && !anti[i])
        .collect();
    if streamed.len() != stream.substreams.len() {
        return Err(invalid(format!(
            "7z: {} files with streams but {} substreams",
            streamed.len(),
            stream.substreams.len()
        )));
    }
    let mut sizes = vec![0u64; num_files];
    let mut crcs: Vec<Option<u32>> = vec![None; num_files];
    let mut folder_of: Vec<Option<usize>> = vec![None; num_files];
    for (k, &idx) in streamed.iter().enumerate() {
        let (folder, size, crc) = stream.substreams[k];
        folder_of[idx] = Some(folder);
        sizes[idx] = size;
        crcs[idx] = crc;
    }
    let mut entries = Vec::with_capacity(num_files);
    for i in 0..num_files {
        let name = names[i].clone();
        let attr = attributes[i].unwrap_or(0);
        let is_dir = name.ends_with('/')
            || name.ends_with('\\')
            || (attributes[i].is_some() && attr & 0x10 != 0);
        entries.push(Entry {
            name: name.trim_end_matches(['/', '\\']).to_owned(),
            is_dir,
            anti: anti[i],
            size: sizes[i],
            crc: crcs[i],
            folder_index: folder_of[i],
        });
    }
    Ok(entries)
}

fn parse_main(r: &mut R<'_>, stream: &StreamInfo) -> io::Result<Vec<Entry>> {
    // After MainStreamsInfo's stream info: FilesInfo (kFilesInfo).
    let id = r.byte()?;
    if id != K_FILES_INFO {
        return Err(invalid(format!("7z: expected FilesInfo, got {id:#x}")));
    }
    let num = r.u64v()? as usize;
    if num > 1_000_000 {
        return Err(invalid("7z: implausible file count"));
    }
    parse_files_info(r, num, stream)
}

/// Read and CRC-check each of a folder's packed streams, which are
/// stored back to back from `offset`.
fn read_packed(
    file: &mut File,
    mut offset: u64,
    folder: &Folder,
    what: &str,
) -> io::Result<Vec<Vec<u8>>> {
    let mut streams = Vec::with_capacity(folder.packed.len());
    for &(size, crc) in &folder.packed {
        let data = read_exact_at(file, offset, size as usize)?;
        if crc.is_some_and(|crc| crc32(&data) != crc) {
            return Err(invalid(format!("7z: {what} CRC mismatch")));
        }
        offset = offset
            .checked_add(size)
            .ok_or_else(|| invalid("7z: packed stream offset overflow"))?;
        streams.push(data);
    }
    Ok(streams)
}

fn decode_folder(
    folder: &Folder,
    packed: &[Vec<u8>],
    out: &mut Vec<u8>,
    keys: &mut Keys,
) -> io::Result<()> {
    // The caller budgets the folder's output; no intermediate stream of
    // a genuine chain is much larger than that.
    let limit = folder
        .unpack_size
        .saturating_add(folder.unpack_size / 4)
        .saturating_add(1 << 16);
    if folder.unpack_sizes.iter().any(|&size| size > limit) {
        return Err(invalid("7z: implausible intermediate stream size"));
    }
    let mut used = vec![false; folder.coders.len()];
    let decoded = run_coder(folder, folder.main_coder, packed, &mut used, keys)?;
    if used.iter().any(|used| !used) {
        return Err(invalid("7z: disconnected coder in folder"));
    }
    out.extend_from_slice(&decoded);
    Ok(())
}

/// Produce the output of coder `index`, first producing its inputs.
/// `used` rejects cycles and bounds the recursion.
fn run_coder(
    folder: &Folder,
    index: usize,
    packed: &[Vec<u8>],
    used: &mut [bool],
    keys: &mut Keys,
) -> io::Result<Vec<u8>> {
    if std::mem::replace(&mut used[index], true) {
        return Err(invalid("7z: cyclic coder chain"));
    }
    let coder = &folder.coders[index];
    let first_input: usize = folder.coders[..index].iter().map(|c| c.inputs).sum();
    let mut inputs: Vec<Cow<'_, [u8]>> = Vec::with_capacity(coder.inputs);
    for input in first_input..first_input + coder.inputs {
        if let Some(&(_, source)) = folder.binds.iter().find(|(bound, _)| *bound == input) {
            inputs.push(Cow::Owned(run_coder(folder, source, packed, used, keys)?));
        } else {
            let stream = folder
                .packed_inputs
                .iter()
                .position(|&packed_input| packed_input == input)
                .and_then(|position| packed.get(position))
                .ok_or_else(|| invalid("7z: coder input is not connected"))?;
            inputs.push(Cow::Borrowed(stream.as_slice()));
        }
    }
    let expected = folder.unpack_sizes[index] as usize;
    let output = if coder.id == BCJ2_ID {
        sevenz_filters::bcj2(&inputs[0], &inputs[1], &inputs[2], &inputs[3], expected)?
    } else {
        let input = inputs
            .pop()
            .ok_or_else(|| invalid("7z: coder has no input"))?;
        match coder.id.as_slice() {
            id if id == COPY_ID => input.into_owned(),
            id if id == codecs::AES_ID => {
                codecs::decrypt(input.into_owned(), &coder.properties, keys, expected)?
            }
            id if id == codecs::DEFLATE_ID => codecs::deflate(&input, expected)?,
            id if id == codecs::BZIP2_ID => codecs::bzip2(&input, expected)?,
            id if id == codecs::PPMD_ID => codecs::ppmd(&input, &coder.properties, expected)?,
            id if id == codecs::ZSTD_ID => codecs::zstd(&input, expected)?,
            [0x03, 0x01, 0x01] => {
                let (props, dict_size) = parse_lzma_props(&coder.properties)?;
                lzma1_decode(&input, expected, props, dict_size)?
            }
            [0x21] => {
                let mut output = Vec::new();
                lzma2_decode(&input, &coder.properties, expected, &mut output)?;
                output
            }
            id => {
                let mut output = input.into_owned();
                if !sevenz_filters::apply(id, &coder.properties, &mut output)? {
                    return Err(invalid(format!("7z: unsupported coder {id:02x?}")));
                }
                output
            }
        }
    };
    if output.len() != expected {
        return Err(invalid("7z: coder unpack size mismatch"));
    }
    Ok(output)
}

fn parse_lzma_props(props: &[u8]) -> io::Result<(u8, u32)> {
    if props.len() != 5 {
        return Err(invalid("7z: bad LZMA properties"));
    }
    let b = props[0];
    if b >= 9 * 5 * 5 {
        return Err(invalid("7z: bad LZMA lc/lp/pb"));
    }
    let dict = u32::from_le_bytes([props[1], props[2], props[3], props[4]]);
    Ok((b, dict))
}

fn lzma1_decode(
    input: &[u8],
    unpacked_size: usize,
    props: u8,
    dict_size: u32,
) -> io::Result<Vec<u8>> {
    crate::archive::lzma::decode_with_dict(input, unpacked_size, props, dict_size)
}

fn lzma2_decode(
    input: &[u8],
    props: &[u8],
    expected_size: usize,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    if props.len() != 1 {
        return Err(invalid("7z: bad LZMA2 properties"));
    }
    let level = props[0];
    if level > 40 {
        return Err(invalid("7z: bad LZMA2 dictionary size"));
    }
    // Dictionary window cap for this coder (level 40 encodes an
    // unlimited dictionary; the expected-size cap below still
    // bounds total output).
    let dict_size: u32 = if level == 40 {
        0
    } else {
        (2u32 + u32::from(level & 1)) << (u32::from(level) / 2 + 11)
    };
    let dict_limit = dict_size as usize;
    // `dict` is the decoder window (trimmed to `dict_limit`);
    // `dict_total` counts bytes since the last dictionary reset
    // for position tracking across state-reset chunks.
    let mut dict: Vec<u8> = Vec::new();
    let mut dict_total: usize = 0;
    let mut decoded_total: usize = 0;
    let mut decoder: Option<crate::archive::lzma::Decoder> = None;
    let mut pos = 0usize;
    while pos < input.len() {
        let ctrl = input[pos];
        pos += 1;
        if ctrl == 0x00 {
            break; // end marker
        }
        if ctrl == 0x01 || ctrl == 0x02 {
            // Uncompressed chunk (0x01 also resets the dictionary).
            if pos + 2 > input.len() {
                return Err(invalid("7z: truncated LZMA2 chunk"));
            }
            let size = usize::from(u16::from_be_bytes([input[pos], input[pos + 1]])) + 1;
            pos += 2;
            if pos.checked_add(size).is_none_or(|end| end > input.len()) {
                return Err(invalid("7z: truncated LZMA2 chunk"));
            }
            decoded_total = decoded_total
                .checked_add(size)
                .filter(|total| *total <= expected_size)
                .ok_or_else(|| invalid("7z: LZMA2 output exceeds declared unpack size"))?;
            if ctrl == 0x01 {
                dict.clear();
                dict_total = 0;
                decoder = None;
            } else if let Some(dec) = &mut decoder {
                dec.advance_pos(size);
            }
            dict.extend_from_slice(&input[pos..pos + size]);
            crate::archive::lzma::trim_dict(&mut dict, dict_limit);
            dict_total = dict_total.saturating_add(size);
            out.extend_from_slice(&input[pos..pos + size]);
            pos += size;
            continue;
        }
        if ctrl >= 0x80 {
            // LZMA chunk: ctrl bits 5-6 are the reset kind
            // (0 none, 1 state, 2 state+new props, 3 +dict reset).
            let reset = (ctrl >> 5) & 0x3;
            let unpack_size = (((ctrl & 0x1F) as usize) << 16)
                + ((input
                    .get(pos)
                    .copied()
                    .ok_or_else(|| invalid("truncated"))? as usize)
                    << 8)
                + input
                    .get(pos + 1)
                    .copied()
                    .ok_or_else(|| invalid("truncated"))? as usize
                + 1;
            let packed_size = ((input
                .get(pos + 2)
                .copied()
                .ok_or_else(|| invalid("truncated"))? as usize)
                << 8)
                + input
                    .get(pos + 3)
                    .copied()
                    .ok_or_else(|| invalid("truncated"))? as usize
                + 1;
            pos += 4;
            let chunk_props = if reset >= 2 {
                let p = input
                    .get(pos)
                    .copied()
                    .ok_or_else(|| invalid("truncated"))?;
                pos += 1;
                Some(p)
            } else {
                None
            };
            if pos
                .checked_add(packed_size)
                .is_none_or(|end| end > input.len())
            {
                return Err(invalid("7z: truncated LZMA2 chunk"));
            }
            // Cap before decoding: the chunk must fit the declared
            // folder size, no matter what its header claims.
            decoded_total = decoded_total
                .checked_add(unpack_size)
                .filter(|total| *total <= expected_size)
                .ok_or_else(|| invalid("7z: LZMA2 output exceeds declared unpack size"))?;
            let chunk = &input[pos..pos + packed_size];
            pos += packed_size;
            let dec = match (reset, chunk_props, &mut decoder) {
                (3, Some(p), slot) => {
                    dict.clear();
                    dict_total = 0;
                    *slot = Some(crate::archive::lzma::Decoder::with_dict_size(p, dict_size)?);
                    slot.as_mut().unwrap()
                }
                (2, Some(p), slot) => {
                    let mut fresh = crate::archive::lzma::Decoder::with_dict_size(p, dict_size)?;
                    fresh.resume_pos(dict_total);
                    *slot = Some(fresh);
                    slot.as_mut().unwrap()
                }
                (1, _, Some(existing)) => {
                    existing.reset(None)?;
                    existing
                }
                (0, _, Some(existing)) => existing,
                _ => return Err(invalid("7z: LZMA2 chunk without decoder state")),
            };
            dec.decode(chunk, unpack_size, &mut dict, out)?;
            dict_total = dict_total.saturating_add(unpack_size);
            continue;
        }
        return Err(invalid("7z: malformed LZMA2 chunk"));
    }
    if decoded_total != expected_size {
        return Err(invalid("7z: LZMA2 unpack size mismatch"));
    }
    Ok(())
}

fn checked_data_offset(pack_pos: u64) -> io::Result<u64> {
    32u64
        .checked_add(pack_pos)
        .ok_or_else(|| invalid("7z: packed stream offset overflow"))
}

fn parse_header_bytes(data: &[u8], file: &mut File, keys: &mut Keys) -> io::Result<ArchiveInfo> {
    let mut r = R { data, pos: 0 };
    let first = r.byte()?;
    match first {
        K_HEADER => {
            if r.byte()? != K_MAIN_STREAMS_INFO {
                return Err(invalid("7z: missing MainStreamsInfo"));
            }
            let stream = parse_stream_info(&mut r)?;
            let entries = parse_main(&mut r, &stream)?;
            Ok(ArchiveInfo {
                entries,
                folders: stream.folders,
                data_offset: checked_data_offset(stream.pack_pos)?,
            })
        }
        K_ENCODED_HEADER => {
            let hstream = parse_stream_info(&mut r)?;
            // Packed header stream is the first packed stream in the file.
            let mut decoded: Vec<u8> = Vec::new();
            let mut offset = checked_data_offset(hstream.pack_pos)?;
            for folder in &hstream.folders {
                if folder.unpack_size > 64 * 1024 * 1024 {
                    return Err(invalid("7z: encoded header unpack size implausible"));
                }
                let packed = read_packed(file, offset, folder, "packed header")?;
                let before = decoded.len();
                decode_folder(folder, &packed, &mut decoded, keys)
                    .map_err(|error| folder.explain(error))?;
                if Some(crc32(&decoded[before..])) != folder.unpack_crc
                    && folder.unpack_crc.is_some()
                {
                    return Err(folder.explain(invalid("7z: header unpack CRC mismatch")));
                }
                offset = offset
                    .checked_add(folder.packed_size()?)
                    .ok_or_else(|| invalid("7z: packed stream offset overflow"))?;
            }
            let mut hr = R {
                data: &decoded,
                pos: 0,
            };
            if hr.byte()? != K_HEADER {
                return Err(invalid("7z: encoded header is not a header"));
            }
            if hr.byte()? != K_MAIN_STREAMS_INFO {
                return Err(invalid("7z: encoded header missing MainStreamsInfo"));
            }
            let stream = parse_stream_info(&mut hr)?;
            let entries = parse_main(&mut hr, &stream)?;
            // Data for the main folders starts after the packed header stream(s).
            let data_offset = checked_data_offset(stream.pack_pos)?;
            Ok(ArchiveInfo {
                entries,
                folders: stream.folders,
                data_offset,
            })
        }
        other => Err(invalid(format!("7z: unknown header id {other:#x}"))),
    }
}

fn read_exact_at(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    // Refuse absurd allocations from untrusted header sizes before
    // allocating: the slice must lie inside the file.
    let file_len = file.metadata()?.len();
    let end = offset
        .checked_add(len as u64)
        .ok_or_else(|| invalid("7z: packed stream offset overflow"))?;
    if end > file_len {
        return Err(invalid("7z: packed stream extends past end of file"));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// Read and parse an archive, returning its info and the open file
/// positioned anywhere (callers seek per folder).
pub(super) fn read_archive(path: &Path, keys: &mut Keys) -> io::Result<(ArchiveInfo, File)> {
    let mut file = File::open(path)?;
    let mut sig = [0u8; 6];
    file.read_exact(&mut sig)?;
    if sig != SIGNATURE {
        return Err(invalid("not a 7z archive"));
    }
    let mut ver = [0u8; 2];
    file.read_exact(&mut ver)?;
    let mut start_crc_b = [0u8; 4];
    file.read_exact(&mut start_crc_b)?;
    let mut next_b = [0u8; 20];
    file.read_exact(&mut next_b)?;
    let next_off = u64::from_le_bytes(next_b[0..8].try_into().unwrap());
    let next_size = u64::from_le_bytes(next_b[8..16].try_into().unwrap());
    let next_crc = u32::from_le_bytes(next_b[16..20].try_into().unwrap());
    let start_crc = u32::from_le_bytes(start_crc_b);
    let _ = ver; // StartHeaderCRC covers only the NextHeader struct
    if crc32(&next_b) != start_crc {
        return Err(invalid("7z start header CRC mismatch"));
    }
    if next_off > (1 << 40) || next_size > (1 << 28) {
        return Err(invalid("7z header size implausible"));
    }
    let mut hdr = vec![0u8; next_size as usize];
    file.seek(SeekFrom::Start(32 + next_off))?;
    file.read_exact(&mut hdr)?;
    if crc32(&hdr) != next_crc {
        return Err(invalid("7z next header CRC mismatch"));
    }
    let info = parse_header_bytes(&hdr, &mut file, keys)?;
    Ok((info, file))
}

impl ArchiveInfo {
    pub(super) fn is_encrypted(&self) -> bool {
        self.folders.iter().any(Folder::is_encrypted)
    }

    pub(super) fn folder_is_encrypted(&self, index: usize) -> bool {
        self.folders.get(index).is_some_and(Folder::is_encrypted)
    }

    /// Decode one folder's packed bytes (read from `file` at the
    /// folder's packed offset) into `out`, verifying CRCs.
    pub(super) fn decode_folder_at(
        &self,
        file: &mut File,
        folder_index: usize,
        out: &mut Vec<u8>,
        keys: &mut Keys,
    ) -> io::Result<()> {
        let folder = self
            .folders
            .get(folder_index)
            .ok_or_else(|| invalid("7z: bad folder index"))?;
        let mut offset = self.data_offset;
        for f in &self.folders[..folder_index] {
            offset = offset
                .checked_add(f.packed_size()?)
                .ok_or_else(|| invalid("7z: packed stream offset overflow"))?;
        }
        let packed = read_packed(file, offset, folder, "packed stream")?;
        let before = out.len();
        decode_folder(folder, &packed, out, keys).map_err(|error| folder.explain(error))?;
        if let Some(crc) = folder.unpack_crc {
            if crc32(&out[before..]) != crc {
                return Err(folder.explain(invalid("7z: unpack CRC mismatch")));
            }
        }
        Ok(())
    }
}

pub(super) fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB88320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[i as usize] = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Write a stored (Copy coder, non-solid) 7z archive: one folder per
/// non-empty file, plain header. This mirrors what `7z -m0=Copy`
/// emits, so external tools read our files. `entries` are
/// (name, is_dir, data) with data empty for directories.
pub(super) fn write_archive<W: Write + Seek>(
    writer: &mut W,
    mut entries: Vec<(String, bool, Vec<u8>)>,
) -> io::Result<()> {
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    // Folders in entry order, one per non-empty file.
    let folders: Vec<(&String, &Vec<u8>)> = entries
        .iter()
        .filter(|(_, is_dir, data)| !is_dir && !data.is_empty())
        .map(|(name, _, data)| (name, data))
        .collect();
    let mut packed: Vec<u8> = Vec::new();
    for (_, data) in &folders {
        packed.extend_from_slice(data);
    }
    let hdr = build_header(&entries, &folders);

    writer.write_all(&SIGNATURE)?;
    writer.write_all(&[0, 4])?;
    let next_off = packed.len() as u64;
    let next_size = hdr.len() as u64;
    let next_crc = crc32(&hdr);
    let mut start = Vec::new();
    start.extend_from_slice(&next_off.to_le_bytes());
    start.extend_from_slice(&next_size.to_le_bytes());
    start.extend_from_slice(&next_crc.to_le_bytes());
    writer.write_all(&crc32(&start).to_le_bytes())?;
    writer.write_all(&start)?;
    debug_assert_eq!(writer.stream_position()?, 32);
    writer.write_all(&packed)?;
    writer.write_all(&hdr)?;
    Ok(())
}

fn build_header(entries: &[(String, bool, Vec<u8>)], folders: &[(&String, &Vec<u8>)]) -> Vec<u8> {
    let mut hdr: Vec<u8> = Vec::new();
    hdr.push(K_HEADER);
    hdr.push(K_MAIN_STREAMS_INFO);
    if !folders.is_empty() {
        // PackInfo: one packed stream per folder, at offset 0.
        hdr.push(K_PACK_INFO);
        write_u64v(&mut hdr, 0);
        write_u64v(&mut hdr, folders.len() as u64);
        hdr.push(K_SIZE);
        for (_, data) in folders {
            write_u64v(&mut hdr, data.len() as u64);
        }
        hdr.push(K_CRC);
        hdr.push(1); // all defined
        for (_, data) in folders {
            hdr.extend_from_slice(&crc32(data).to_le_bytes());
        }
        hdr.push(K_END);
        // UnpackInfo (CodersInfo): kFolder, NumFolders, External=0,
        // one Copy coder per folder, then unpack sizes and CRCs.
        hdr.push(K_UNPACK_INFO);
        hdr.push(K_FOLDER);
        write_u64v(&mut hdr, folders.len() as u64);
        hdr.push(0); // external
        for _ in folders {
            write_u64v(&mut hdr, 1); // NumCoders
            hdr.push(0x01); // coder: id len 1, no props/complex
            hdr.extend_from_slice(COPY_ID);
        }
        hdr.push(K_CODERS_UNPACK_SIZE);
        for (_, data) in folders {
            write_u64v(&mut hdr, data.len() as u64);
        }
        hdr.push(K_CRC);
        hdr.push(1);
        for (_, data) in folders {
            hdr.extend_from_slice(&crc32(data).to_le_bytes());
        }
        hdr.push(K_END); // UnpackInfo
    }
    hdr.push(K_END); // MainStreamsInfo
    hdr.push(K_FILES_INFO);
    write_u64v(&mut hdr, entries.len() as u64);
    if !entries.is_empty() {
        // kEmptyStream: Size, then bits (1 = no stream: dirs, empty files).
        let bits: Vec<bool> = entries
            .iter()
            .map(|(_, is_dir, data)| *is_dir || data.is_empty())
            .collect();
        hdr.push(K_EMPTY_STREAM);
        write_u64v(&mut hdr, bits.len().div_ceil(8) as u64);
        write_boolvec(&mut hdr, &bits);
        // kEmptyFile: bits over the empty-stream entries (1 = empty file).
        let empty_bits: Vec<bool> = entries
            .iter()
            .filter(|(_, is_dir, data)| *is_dir || data.is_empty())
            .map(|(_, is_dir, _)| !is_dir)
            .collect();
        if !empty_bits.is_empty() {
            hdr.push(K_EMPTY_FILE);
            write_u64v(&mut hdr, empty_bits.len().div_ceil(8) as u64);
            write_boolvec(&mut hdr, &empty_bits);
        }
        // kName: Size, External=0, UTF-16LE null-terminated names.
        hdr.push(K_NAME);
        let mut names: Vec<u8> = Vec::new();
        for (name, _, _) in entries {
            for unit in name.encode_utf16() {
                names.extend_from_slice(&unit.to_le_bytes());
            }
            names.extend_from_slice(&0u16.to_le_bytes());
        }
        write_u64v(&mut hdr, (names.len() + 1) as u64);
        hdr.push(0);
        hdr.extend_from_slice(&names);
        // kWinAttributes: Size, AllAreDefined=1, External=0, u32 per file.
        hdr.push(K_ATTRIBUTES);
        write_u64v(&mut hdr, (2 + 4 * entries.len()) as u64);
        hdr.push(1);
        hdr.push(0);
        for (_, is_dir, _) in entries {
            let attr: u32 = if *is_dir { 0x10 } else { 0x20 };
            hdr.extend_from_slice(&attr.to_le_bytes());
        }
    }
    hdr.push(K_END); // FilesInfo
    hdr.push(K_END); // Header
    hdr
}

fn write_boolvec(out: &mut Vec<u8>, bits: &[bool]) {
    let mut byte = 0u8;
    for (i, b) in bits.iter().enumerate() {
        if *b {
            byte |= 1 << (7 - (i % 8));
        }
        if i % 8 == 7 {
            out.push(byte);
            byte = 0;
        }
    }
    if !bits.len().is_multiple_of(8) {
        out.push(byte);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        write_u64v(&mut out, value);
        out
    }

    #[test]
    fn varint_spec_vectors() {
        // Vectors from real 7z streams (see 7zFormat.txt encoding table).
        assert_eq!(encode(3801), vec![0x8E, 0xD9]);
        assert_eq!(encode(1_490_769), vec![0xD6, 0x51, 0xBF]);
        assert_eq!(encode(5_500_047), vec![0xE0, 0x8F, 0xEC, 0x53]);
    }

    #[test]
    fn varint_round_trip_boundaries() {
        for value in [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            2_097_151,
            2_097_152,
            5_500_047,
            1 << 35,
            (1 << 57) + 12345,
            u64::MAX,
        ] {
            let bytes = encode(value);
            let mut r = R {
                data: &bytes,
                pos: 0,
            };
            assert_eq!(r.u64v().unwrap(), value, "value {value}");
        }
    }

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn long_integers_do_not_overflow() {
        for first in [0xFEu8, 0xFF] {
            let mut data = vec![first];
            data.extend([1u8; 8]);
            let mut r = R {
                data: &data,
                pos: 0,
            };
            assert!(r.u64v().unwrap() > 0);
        }
    }

    #[test]
    fn lzma2_output_capped_at_declared_size() {
        // One uncompressed chunk holding 10 bytes, then the end
        // marker. Declaring fewer bytes than the chunk contains
        // must fail instead of decompressing past the declared
        // folder size.
        let mut stream = vec![0x01, 0x00, 0x09];
        stream.extend_from_slice(b"0123456789");
        stream.push(0x00);
        let mut out = Vec::new();
        assert!(lzma2_decode(&stream, &[0], 5, &mut out).is_err());
        let mut out = Vec::new();
        lzma2_decode(&stream, &[0], 10, &mut out).unwrap();
        assert_eq!(out, b"0123456789");
        // Declaring more than the stream produces is also an error.
        let mut out = Vec::new();
        assert!(lzma2_decode(&stream, &[0], 11, &mut out).is_err());
    }

    #[test]
    fn folder_offset_overflow_is_rejected() {
        let folder = |packed_size| Folder {
            coders: vec![Coder {
                id: vec![0],
                properties: Vec::new(),
                inputs: 1,
            }],
            binds: Vec::new(),
            packed_inputs: vec![0],
            unpack_sizes: vec![0],
            main_coder: 0,
            unpack_size: 0,
            unpack_crc: None,
            packed: vec![(packed_size, None)],
        };
        let info = ArchiveInfo {
            entries: Vec::new(),
            folders: vec![folder(u64::MAX), folder(1)],
            data_offset: 0,
        };
        let path =
            std::env::temp_dir().join(format!("folnix-offset-overflow-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        let mut out = Vec::new();
        let result = info.decode_folder_at(&mut file, 1, &mut out, &mut Keys::new(None));
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err(), "overflowing packed offset must fail");
    }
    #[test]
    fn lzma2_stream_longer_than_dictionary_window() {
        // Raw LZMA2 stream (dict=4096) of 150_000 patterned bytes:
        // longer than the window, so dict trimming engages while
        // position tracking must stay aligned.
        const LZMA2_STREAM_DICT4K: &[u8] = &[
            0xe2, 0x49, 0xef, 0x01, 0x4e, 0x5d, 0x00, 0x03, 0x8a, 0x56, 0x95, 0x4c, 0xcc, 0x3e,
            0xe0, 0xdb, 0x96, 0x36, 0x59, 0x94, 0xac, 0x8b, 0xf4, 0x0a, 0x9a, 0xd6, 0x61, 0xb6,
            0x84, 0xa2, 0xc5, 0x78, 0xce, 0x9f, 0x4e, 0x03, 0xe2, 0xc1, 0x3c, 0x00, 0x57, 0x56,
            0x1f, 0x91, 0x60, 0xf7, 0x86, 0x63, 0x28, 0xfa, 0x64, 0x13, 0xdc, 0xef, 0xa0, 0x12,
            0xff, 0x38, 0x67, 0xa9, 0xbb, 0xd6, 0x85, 0x44, 0x87, 0x4a, 0xa0, 0x0a, 0xd6, 0x41,
            0xcb, 0x28, 0x08, 0xeb, 0xee, 0xa8, 0x93, 0x7c, 0x51, 0x41, 0x49, 0x99, 0x5d, 0xa0,
            0x3d, 0x62, 0x7f, 0x1c, 0x44, 0x45, 0xf5, 0x07, 0x2c, 0x9e, 0xa6, 0x84, 0x3a, 0x13,
            0xcd, 0x2b, 0x1b, 0x44, 0x96, 0xaa, 0x2a, 0xb6, 0x3a, 0x00, 0xbb, 0x62, 0x2c, 0x6f,
            0xe3, 0x00, 0x46, 0x84, 0xbf, 0xa0, 0x11, 0xaa, 0xff, 0x91, 0x91, 0xd2, 0xf0, 0x95,
            0xce, 0xfe, 0xeb, 0xb4, 0x1e, 0xd1, 0x9a, 0xa6, 0x09, 0x3a, 0x80, 0x35, 0x5c, 0xa9,
            0x16, 0xde, 0xd0, 0x45, 0x0e, 0x27, 0xe6, 0x2a, 0x65, 0x6d, 0x9b, 0xea, 0xdb, 0x65,
            0x73, 0x71, 0xc9, 0x3b, 0xd1, 0xbf, 0x74, 0x13, 0x60, 0x49, 0xa6, 0x80, 0x6e, 0x77,
            0x96, 0xfa, 0x11, 0x8d, 0xba, 0xf8, 0x90, 0x00, 0x07, 0x1d, 0x91, 0x47, 0x16, 0x95,
            0xe1, 0x7e, 0xbb, 0xdd, 0x07, 0x38, 0xa8, 0x0c, 0x77, 0x72, 0x4f, 0x81, 0x08, 0x14,
            0xb7, 0xf2, 0x4c, 0xde, 0xe0, 0x27, 0xa7, 0x2f, 0xf8, 0x7e, 0xa8, 0x5b, 0x24, 0x61,
            0xc8, 0xe7, 0x27, 0x1b, 0xfd, 0x80, 0x14, 0xf2, 0x8a, 0xd7, 0x29, 0xc1, 0x75, 0x9f,
            0x66, 0x8c, 0x0a, 0x98, 0x72, 0x05, 0x9d, 0x89, 0x67, 0x11, 0x01, 0xc1, 0x3d, 0xc2,
            0x38, 0x9e, 0xa8, 0x9c, 0x72, 0x30, 0xfd, 0x0d, 0x09, 0x7c, 0x09, 0x7d, 0xbe, 0x8a,
            0xba, 0x15, 0x6e, 0x9e, 0x1d, 0xa6, 0x56, 0xb0, 0x9b, 0x71, 0xd7, 0x23, 0xf6, 0xba,
            0x23, 0xa7, 0x2e, 0xf3, 0xe8, 0xe8, 0x44, 0xb9, 0x8f, 0x00, 0xd8, 0x8b, 0x35, 0x3a,
            0xda, 0x9c, 0x4b, 0x3e, 0x12, 0x41, 0x2e, 0x77, 0xd4, 0xd0, 0x03, 0xe5, 0x9a, 0xdb,
            0x48, 0x98, 0x61, 0xb4, 0x95, 0xa2, 0xf3, 0x5f, 0x1d, 0xb2, 0x61, 0x33, 0x53, 0xc7,
            0x4f, 0x86, 0xc7, 0xb9, 0x0e, 0x9c, 0xe0, 0xc4, 0x0b, 0xd9, 0x07, 0x56, 0x5a, 0x65,
            0x99, 0xaa, 0x18, 0x78, 0xda, 0xac, 0xa0, 0xcc, 0x7d, 0xd3, 0xb0, 0x70, 0x49, 0xa7,
            0x05, 0x26, 0xbf, 0x00, 0x00, 0x00,
        ];
        let mut out = Vec::new();
        lzma2_decode(LZMA2_STREAM_DICT4K, &[0], 150_000, &mut out).unwrap();
        let expected: Vec<u8> = (0..150_000)
            .map(|i| (((i % 3000) * 31 + 7) % 251) as u8)
            .collect();
        assert_eq!(out, expected);
    }
}
