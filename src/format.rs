//! DawnBundle v1. The file index is outside the 7z payload so a generator can
//! compare updates without decompressing the base resources.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

pub type Id = [u8; 32];
pub const BASE: &[u8; 21] = b"dawnbundle_base_file\0";
pub const DIFF: &[u8; 21] = b"dawnbundle_diff_file\0";
pub const BASE_ID: &[u8; 24] = b"dawnbundle_base_file_id\0";
pub const DIFF_ID: &[u8; 24] = b"dawnbundle_diff_file_id\0";
const MAGIC: &[u8; 10] = b"DawnBundle";
const VERSION: u16 = 1;
pub const ID_OFFSET: usize = MAGIC.len() + 2 + BASE.len() + BASE_ID.len();

#[derive(Clone, Copy, Default)]
pub struct Entry {
    pub size: u64,
    pub packed: u64,
    // Computed once while opening a bundle. Relative to the first packed
    // stream, and never written to the v1 index.
    pub packed_offset: u64,
    pub crc: u32,
    pub sha256: Id,
}

#[derive(Default)]
pub struct Header {
    pub parent: Option<Id>,
    pub files: BTreeMap<String, Entry>,
    pub removed: BTreeSet<String>,
}

pub fn check_name(name: &str) -> Result<()> {
    ensure!(
        name.len() <= u16::MAX as usize
            && !name.contains(['\0', '\\', ':'])
            && name.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "invalid resource path {name:?}"
    );
    Ok(())
}

fn put_name(output: &mut Vec<u8>, name: &str) {
    output.extend((name.len() as u16).to_le_bytes());
    output.extend(name.as_bytes());
}

pub fn read_bytes<const N: usize>(input: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_name(input: &mut impl Read) -> Result<String> {
    let len = u16::from_le_bytes(read_bytes(input)?);
    let mut bytes = vec![0; usize::from(len)];
    input.read_exact(&mut bytes)?;
    let name = String::from_utf8(bytes)?;
    check_name(&name)?;
    Ok(name)
}

impl Header {
    pub fn marks(&self) -> (&'static [u8; 21], &'static [u8; 24]) {
        if self.parent.is_some() {
            (DIFF, DIFF_ID)
        } else {
            (BASE, BASE_ID)
        }
    }

    // Leave our own ID zero until the entire bundle is written and hashed.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let (mark, id_mark) = self.marks();
        let mut out = Vec::new();
        out.extend(MAGIC);
        out.extend(VERSION.to_le_bytes());
        out.extend(mark);
        out.extend(id_mark);
        out.extend([0; 32]);
        let offset = out.len();
        out.extend([0; 8]);
        if let Some(parent) = self.parent {
            out.extend(BASE_ID);
            out.extend(parent);
        }
        out.extend(u32::try_from(self.files.len())?.to_le_bytes());
        out.extend(u32::try_from(self.removed.len())?.to_le_bytes());
        for (name, entry) in &self.files {
            put_name(&mut out, name);
            out.extend(entry.size.to_le_bytes());
            out.extend(entry.packed.to_le_bytes());
            out.extend(entry.crc.to_le_bytes());
            out.extend(entry.sha256);
        }
        for name in &self.removed {
            put_name(&mut out, name);
        }
        let len = out.len() as u64;
        out[offset..offset + 8].copy_from_slice(&len.to_le_bytes());
        Ok(out)
    }

    pub fn read_mark(input: &mut impl Read) -> Result<[u8; 21]> {
        ensure!(&read_bytes(input)? == MAGIC, "invalid DawnBundle signature");
        ensure!(
            u16::from_le_bytes(read_bytes(input)?) == VERSION,
            "unsupported DawnBundle version"
        );
        let mark = read_bytes(input)?;
        ensure!(&mark == BASE || &mark == DIFF, "invalid DawnBundle mark");
        Ok(mark)
    }

    pub fn read_id(input: &mut impl Read, mark: &[u8; 21]) -> Result<Id> {
        let id_mark = if mark == BASE { BASE_ID } else { DIFF_ID };
        ensure!(&read_bytes(input)? == id_mark, "invalid ID mark");
        read_bytes(input)
    }

    pub fn read_index(input: &mut (impl Read + Seek), mark: &[u8; 21]) -> Result<(Self, u64)> {
        let offset = u64::from_le_bytes(read_bytes(input)?);
        let remaining = offset
            .checked_sub(input.stream_position()?)
            .context("invalid payload offset")?;
        let mut index = input.take(remaining);
        let mut header = Self::default();
        if mark == DIFF {
            ensure!(&read_bytes(&mut index)? == BASE_ID, "missing base ID mark");
            header.parent = Some(read_bytes(&mut index)?);
        }
        let files = u32::from_le_bytes(read_bytes(&mut index)?);
        let removed = u32::from_le_bytes(read_bytes(&mut index)?);
        ensure!(mark == DIFF || removed == 0, "base contains deletions");
        let mut packed_offset = 0u64;
        for _ in 0..files {
            let name = read_name(&mut index)?;
            ensure!(
                header
                    .files
                    .keys()
                    .next_back()
                    .is_none_or(|prev| prev < &name),
                "unsorted or duplicate file"
            );
            let entry = Entry {
                size: u64::from_le_bytes(read_bytes(&mut index)?),
                packed: u64::from_le_bytes(read_bytes(&mut index)?),
                packed_offset,
                crc: u32::from_le_bytes(read_bytes(&mut index)?),
                sha256: read_bytes(&mut index)?,
            };
            ensure!(
                (entry.size == 0) == (entry.packed == 0),
                "invalid packed size"
            );
            packed_offset = packed_offset
                .checked_add(entry.packed)
                .context("packed data too large")?;
            header.files.insert(name, entry);
        }
        for _ in 0..removed {
            let name = read_name(&mut index)?;
            ensure!(
                !header.files.contains_key(&name)
                    && header.removed.last().is_none_or(|prev| prev < &name),
                "invalid deletion"
            );
            header.removed.insert(name);
        }
        ensure!(index.limit() == 0, "invalid index length");
        Ok((header, offset))
    }
}

pub fn bundle_id(file: &mut (impl Read + Seek)) -> Result<Id> {
    file.rewind()?;
    let mut hash = Sha256::new();
    hash.update(read_bytes::<ID_OFFSET>(file)?);
    hash.update([0; 32]);
    file.seek_relative(32)?;
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().into())
}
