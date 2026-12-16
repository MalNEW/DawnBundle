//! Streaming access to a single resource in an already verified bundle.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Take};
use std::sync::{Arc, Mutex};

use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};

use crate::format::Entry;

// Each decoder owns its position. Hold the file lock only while fetching a
// block of compressed data, never during decompression or caller I/O.
struct PackedStream {
    file: Arc<Mutex<File>>,
    position: u64,
}

impl Read for PackedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("bundle file lock poisoned"))?;
        file.seek(SeekFrom::Start(self.position))?;
        let n = file.read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}

/// An independent reader over a single resource. It never extracts to disk.
///
/// Reading through the final byte verifies the size, CRC-32 and SHA-256.
/// Dropping a partial stream stops decoding without checking the unread tail.
pub struct ResourceReader {
    decoder: Option<DeflateDecoder<Take<PackedStream>>>,
    entry: Entry,
    remaining: u64,
    crc: crc32fast::Hasher,
    sha256: Sha256,
}

impl ResourceReader {
    pub(crate) fn new(file: &Arc<Mutex<File>>, start: u64, entry: &Entry) -> io::Result<Self> {
        let decoder = (entry.packed != 0).then(|| {
            let stream = PackedStream {
                file: Arc::clone(file),
                position: start + entry.packed_offset,
            };
            DeflateDecoder::new(stream.take(entry.packed))
        });
        let mut reader = Self {
            decoder,
            entry: *entry,
            remaining: entry.size,
            crc: crc32fast::Hasher::new(),
            sha256: Sha256::new(),
        };
        // Empty 7z files have no compressed stream and no final read.
        if reader.is_empty() {
            reader.verify()?;
        }
        Ok(reader)
    }

    /// Total uncompressed size in bytes.
    pub fn len(&self) -> u64 {
        self.entry.size
    }

    /// Whether this resource has zero bytes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn verify(&mut self) -> io::Result<()> {
        if let Some(decoder) = &mut self.decoder
            && (decoder.read(&mut [0])? != 0 || decoder.total_in() != self.entry.packed)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid compressed resource length",
            ));
        }
        let hash: [u8; 32] = self.sha256.clone().finalize().into();
        if hash != self.entry.sha256 || self.crc.clone().finalize() != self.entry.crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "resource checksum mismatch",
            ));
        }
        Ok(())
    }
}

impl Read for ResourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let limit = self.remaining.min(buf.len() as u64) as usize;
        let decoder = self
            .decoder
            .as_mut()
            .expect("nonempty resource has a stream");
        let n = decoder.read(&mut buf[..limit])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated resource",
            ));
        }
        self.sha256.update(&buf[..n]);
        self.crc.update(&buf[..n]);
        self.remaining -= n as u64;
        if self.remaining == 0 {
            self.verify()?;
        }
        Ok(n)
    }
}
