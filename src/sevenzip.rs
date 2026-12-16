//! The 7z subset used in DawnBundle v1. Each nonempty resource is a separate
//! Deflate stream, so reading one resource doesn't decompress its neighbors.
//! See the [7z format specification](https://github.com/ip7z/7zip/blob/main/DOC/7zFormat.txt).

use std::collections::BTreeMap;

use anyhow::{Context, Result};

use crate::format::Entry;

pub const SIGNATURE_SIZE: u64 = 32;

// A 7z UINT64 stores the number of following bytes in the leading one bits.
fn number(out: &mut Vec<u8>, value: u64) {
    for extra in 0..8 {
        if value < 1 << (7 * (extra + 1)) {
            let prefix = !((0xff_u16 >> extra) as u8);
            out.push(prefix | (value >> (8 * extra)) as u8);
            out.extend(&value.to_le_bytes()[..extra]);
            return;
        }
    }
    out.push(0xff);
    out.extend(value.to_le_bytes());
}

fn bitset(out: &mut Vec<u8>, tag: u8, count: usize, bits: impl Iterator<Item = bool>) {
    out.push(tag);
    number(out, count.div_ceil(8) as u64);
    for (i, set) in bits.enumerate() {
        if i % 8 == 0 {
            out.push(0);
        }
        if set {
            *out.last_mut().unwrap() |= 0x80 >> (i % 8);
        }
    }
}

fn directory(files: &BTreeMap<String, Entry>) -> Vec<u8> {
    // No entries means a signature header with a zero-length next header.
    if files.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0x01]; // Header
    let streams: Vec<_> = files.values().filter(|e| e.size != 0).collect();
    if !streams.is_empty() {
        out.extend([0x04, 0x06, 0]); // MainStreamsInfo, PackInfo, PackPos
        number(&mut out, streams.len() as u64);
        out.push(0x09); // Size
        for entry in &streams {
            number(&mut out, entry.packed);
        }
        out.extend([0, 0x07, 0x0b]); // End, UnPackInfo, Folder
        number(&mut out, streams.len() as u64);
        out.push(0); // Inline folders
        for _ in &streams {
            out.extend([1, 3, 0x04, 0x01, 0x08]); // One coder, 3-byte Deflate ID
        }
        out.push(0x0c); // CodersUnPackSize
        for entry in &streams {
            number(&mut out, entry.size);
        }
        out.extend([0x0a, 1]); // All unpacked CRCs defined
        for entry in &streams {
            out.extend(entry.crc.to_le_bytes());
        }
        out.extend([0, 0x08, 0, 0]); // End, default SubStreamsInfo, end streams
    }

    out.push(0x05); // FilesInfo
    number(&mut out, files.len() as u64);
    let empty = files.len() - streams.len();
    if empty != 0 {
        // Empty resources have no stream and must be marked as files.
        bitset(
            &mut out,
            0x0e,
            files.len(),
            files.values().map(|e| e.size == 0),
        );
        bitset(&mut out, 0x0f, empty, std::iter::repeat_n(true, empty));
    }

    out.push(0x11); // Names, inline UTF-16LE with null terminators
    let units: usize = files
        .keys()
        .map(|name| name.encode_utf16().count() + 1)
        .sum();
    number(&mut out, 1 + 2 * units as u64);
    out.push(0);
    for name in files.keys() {
        for unit in name.encode_utf16().chain([0]) {
            out.extend(unit.to_le_bytes());
        }
    }
    out.extend([0, 0]); // End FilesInfo, end Header
    out
}

// With a canonical 7z layout, the parser can check both archive headers
// against the DawnBundle index without a general-purpose 7z decoder.
pub fn headers(files: &BTreeMap<String, Entry>) -> Result<([u8; 32], Vec<u8>)> {
    let packed = files
        .values()
        .try_fold(0u64, |sum, e| sum.checked_add(e.packed))
        .context("packed data too large")?;
    let directory = directory(files);
    let mut signature = [0; 32];
    signature[..8].copy_from_slice(b"7z\xbc\xaf\x27\x1c\x00\x04");
    signature[12..20].copy_from_slice(&packed.to_le_bytes());
    signature[20..28].copy_from_slice(&(directory.len() as u64).to_le_bytes());
    signature[28..].copy_from_slice(&crc32fast::hash(&directory).to_le_bytes());
    let crc = crc32fast::hash(&signature[12..]);
    signature[8..12].copy_from_slice(&crc.to_le_bytes());
    Ok((signature, directory))
}
