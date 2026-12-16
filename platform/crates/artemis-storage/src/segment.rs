use super::{Compression, Manifest, Segment, SnapshotBlock, StorageError, number};
use std::{borrow::Cow, io::Read};

const RAW_MAGIC: &[u8; 8] = b"ARTSEG01";
const ZSTD_MAGIC: &[u8; 8] = b"ARTSEG02";
const RAW_HEADER: usize = 48;
pub(super) const MAX_HEADER: usize = 56;

pub(super) fn encode(
    block: &SnapshotBlock,
    manifest: &Manifest,
    compression: Compression,
) -> Result<(Vec<u8>, Option<usize>), StorageError> {
    let compressed = if compression == Compression::Zstd {
        Some(
            zstd::stream::encode_all(block.payload.as_slice(), 3)
                .map_err(|_| StorageError::Corrupt("could not encode snapshot"))?,
        )
    } else {
        None
    };
    let compressed = compressed.filter(|encoded| {
        encoded.len().saturating_add(MAX_HEADER) < block.payload.len() + RAW_HEADER
    });
    let (magic, header, payload) = if let Some(encoded) = &compressed {
        (ZSTD_MAGIC, MAX_HEADER, encoded.as_slice())
    } else {
        (RAW_MAGIC, RAW_HEADER, block.payload.as_slice())
    };
    let mut bytes = Vec::with_capacity(header + payload.len());
    bytes.extend_from_slice(magic);
    bytes.extend_from_slice(&manifest.database_id.to_le_bytes());
    bytes.extend_from_slice(&manifest.through_sequence.to_le_bytes());
    bytes.extend_from_slice(&block.partition.to_le_bytes());
    bytes.extend_from_slice(&(block.payload.len() as u32).to_le_bytes());
    if compressed.is_some() {
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&[1, 0, 0, 0]);
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes);
    crc.update(payload);
    bytes.extend_from_slice(&crc.finalize().to_le_bytes());
    bytes.extend_from_slice(payload);
    Ok((bytes, compressed.as_ref().map(Vec::len)))
}

pub(super) fn decode<'a>(
    bytes: &'a [u8],
    segment: &Segment,
    manifest: &Manifest,
) -> Result<Cow<'a, [u8]>, StorageError> {
    let (magic, header, encoded_length) = if let Some(length) = segment.encoded_bytes {
        (ZSTD_MAGIC, MAX_HEADER, length)
    } else {
        (RAW_MAGIC, RAW_HEADER, segment.payload_bytes)
    };
    if bytes.len() != encoded_length + header
        || &bytes[..8] != magic
        || u128::from_le_bytes(number(&bytes[8..24])?) != manifest.database_id
        || u64::from_le_bytes(number(&bytes[24..32])?) != manifest.through_sequence
        || i64::from_le_bytes(number(&bytes[32..40])?) != segment.partition
        || u32::from_le_bytes(number(&bytes[40..44])?) as usize != segment.payload_bytes
    {
        return Err(StorageError::Corrupt("invalid snapshot header"));
    }
    if segment.encoded_bytes.is_some()
        && (u32::from_le_bytes(number(&bytes[44..48])?) as usize != encoded_length
            || bytes[48..52] != [1, 0, 0, 0])
    {
        return Err(StorageError::Corrupt(
            "unknown snapshot codec, flags or encoded size",
        ));
    }
    let crc_index = header - 4;
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..crc_index]);
    crc.update(&bytes[header..]);
    if crc.finalize() != u32::from_le_bytes(number(&bytes[crc_index..header])?) {
        return Err(StorageError::Corrupt("snapshot checksum mismatch"));
    }
    let encoded = &bytes[header..];
    if segment.encoded_bytes.is_none() {
        return Ok(Cow::Borrowed(encoded));
    }
    let fail = |_| StorageError::Corrupt("invalid or excessive compressed snapshot");
    let mut decoder = zstd::stream::read::Decoder::new(encoded).map_err(fail)?;
    decoder.window_log_max(23).map_err(fail)?;
    let mut decoded = Vec::new();
    decoder
        .take(segment.payload_bytes as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(fail)?;
    if decoded.len() != segment.payload_bytes {
        return Err(StorageError::Corrupt("snapshot decoded size mismatch"));
    }
    Ok(Cow::Owned(decoded))
}
