//! Zero-dependency OpenSubtitles.com 64 KiB `moviehash` computation.
//!
//! Sums little-endian `u64` words across the first 64 KiB and last 64 KiB of the media file
//! plus total byte length using wrapping 64-bit addition (`< 2 ms` even on huge NAS files).
//! Does *not* open filesystem paths directly (callers pass a `Read + Seek` handle or chunks).

use std::io::{self, Read, Seek, SeekFrom};

/// Chunk size read from the start and end of a video file for OSDB `moviehash`.
pub const OSDB_HASH_CHUNK_BYTES: usize = 65_536;
/// Minimum file size required for OSDB `moviehash` (128 KiB).
pub const OSDB_MIN_FILE_BYTES: u64 = (OSDB_HASH_CHUNK_BYTES as u64) * 2;

/// Computes the 16-character lowercase hex OpenSubtitles `moviehash` from the first and last
/// 64 KiB chunks and total `file_size`. Returns `None` if `file_size < 128 KiB` or chunks are short.
pub fn compute_osdb_moviehash_from_chunks(
    first_64k: &[u8],
    last_64k: &[u8],
    file_size: u64,
) -> Option<String> {
    if file_size < OSDB_MIN_FILE_BYTES
        || first_64k.len() < OSDB_HASH_CHUNK_BYTES
        || last_64k.len() < OSDB_HASH_CHUNK_BYTES
    {
        return None;
    }
    let mut hash = file_size;
    for chunk in first_64k[..OSDB_HASH_CHUNK_BYTES].as_chunks::<8>().0 {
        hash = hash.wrapping_add(u64::from_le_bytes(*chunk));
    }
    for chunk in last_64k[..OSDB_HASH_CHUNK_BYTES].as_chunks::<8>().0 {
        hash = hash.wrapping_add(u64::from_le_bytes(*chunk));
    }
    Some(format!("{hash:016x}"))
}

/// Reads only the first and last 64 KiB from `reader` and computes the OSDB `moviehash`.
pub fn compute_osdb_moviehash_reader<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
) -> io::Result<Option<String>> {
    if file_size < OSDB_MIN_FILE_BYTES {
        return Ok(None);
    }
    let mut first = vec![0u8; OSDB_HASH_CHUNK_BYTES];
    let mut last = vec![0u8; OSDB_HASH_CHUNK_BYTES];
    reader.seek(SeekFrom::Start(0))?;
    reader.read_exact(&mut first)?;
    reader.seek(SeekFrom::Start(file_size - OSDB_HASH_CHUNK_BYTES as u64))?;
    reader.read_exact(&mut last)?;
    Ok(compute_osdb_moviehash_from_chunks(&first, &last, file_size))
}
