use crate::error::{CowDeltaError, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

/// Legacy v1 magic written by early bdiff prototypes; still accepted on read.
pub const LEGACY_MAGIC_V1: &[u8; 8] = b"BDIFFv1\0";
pub const MAGIC_V2: &[u8; 8] = b"COWDv2\0\0";
pub const BLOCK_SIZE: usize = 4096;
pub const MAX_OPS_LIMIT: usize = 10_000_000;
const MAX_HEADER_BYTES: u64 = MAX_OPS_LIMIT as u64 * 32 + 4096;
pub const MIN_BLOCK_SIZE: u32 = 512;
pub const MAX_BLOCK_SIZE: u32 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RangeKind {
    Data,
    Hole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffOp {
    pub kind: RangeKind,
    pub logical_offset: u64,
    pub length: u64,
}

impl DiffOp {
    pub fn data(logical_offset: u64, length: u64) -> Self {
        Self {
            kind: RangeKind::Data,
            logical_offset,
            length,
        }
    }

    pub fn hole(logical_offset: u64, length: u64) -> Self {
        Self {
            kind: RangeKind::Hole,
            logical_offset,
            length,
        }
    }

    pub fn end(&self) -> u64 {
        self.logical_offset.saturating_add(self.length)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompressionKind {
    None,
    Zstd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegacyDiffRange {
    logical_offset: u64,
    length: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegacyHeaderV1 {
    magic: [u8; 8],
    target_size: u64,
    base_size: u64,
    ranges: Vec<LegacyDiffRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CowDeltaHeader {
    pub magic: [u8; 8],
    pub version: u16,
    pub compression: CompressionKind,
    pub block_size: u32,
    pub target_size: u64,
    pub base_size: Option<u64>,
    pub base_hash: Option<[u8; 32]>,
    pub target_hash: Option<[u8; 32]>,
    pub payload_hash: Option<[u8; 32]>,
    pub ops: Vec<DiffOp>,
}

impl CowDeltaHeader {
    #[allow(clippy::too_many_arguments)]
    pub fn new_v2(
        compression: CompressionKind,
        block_size: u32,
        target_size: u64,
        base_size: Option<u64>,
        base_hash: Option<[u8; 32]>,
        target_hash: Option<[u8; 32]>,
        payload_hash: Option<[u8; 32]>,
        ops: Vec<DiffOp>,
    ) -> Self {
        Self {
            magic: *MAGIC_V2,
            version: 2,
            compression,
            block_size,
            target_size,
            base_size,
            base_hash,
            target_hash,
            payload_hash,
            ops,
        }
    }

    pub fn serialized_size(&self) -> Result<u64> {
        Ok(bincode::serialized_size(self)?)
    }

    pub fn payload_offset(&self) -> Result<u64> {
        let size = self.serialized_size()?;
        Ok(align_up(size, BLOCK_SIZE as u64))
    }

    pub fn write_padded<W: Write + Seek>(&self, writer: &mut W) -> Result<u64> {
        writer.seek(SeekFrom::Start(0))?;
        let header_size = self.serialized_size()?;
        let payload_offset = align_up(header_size, BLOCK_SIZE as u64);
        let padding_len = (payload_offset - header_size) as usize;

        {
            let mut buf = BufWriter::new(&mut *writer);
            bincode::serialize_into(&mut buf, self)?;
            if padding_len > 0 {
                let padding = vec![0u8; padding_len];
                buf.write_all(&padding)?;
            }
            buf.flush()?;
        }

        Ok(payload_offset)
    }

    /// Reads either v1 or v2 header and returns `(header, payload_offset)`.
    /// Always safe with BufReader because `payload_offset` is computed from serialized size.
    pub fn read_from<R: Read + Seek>(reader: &mut R) -> Result<(Self, u64)> {
        reader.seek(SeekFrom::Start(0))?;
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic)?;
        reader.seek(SeekFrom::Start(0))?;

        let mut buf = BufReader::new((&mut *reader).take(MAX_HEADER_BYTES));
        if &magic == MAGIC_V2 {
            let header: Self = bincode::deserialize_from(&mut buf)?;
            if header.magic != *MAGIC_V2 || header.version != 2 {
                return Err(CowDeltaError::InvalidFormat("corrupt v2 header".into()));
            }
            if header.ops.len() > MAX_OPS_LIMIT {
                return Err(CowDeltaError::InvalidFormat(format!(
                    "ops count {} exceeds safety limit",
                    header.ops.len()
                )));
            }
            validate_ops(&header.ops, header.target_size, true)?;
            let payload_offset = header.payload_offset()?;
            Ok((header, payload_offset))
        } else if &magic == LEGACY_MAGIC_V1 {
            let v1: LegacyHeaderV1 = bincode::deserialize_from(&mut buf)?;
            if v1.ranges.len() > MAX_OPS_LIMIT {
                return Err(CowDeltaError::InvalidFormat(format!(
                    "v1 range count {} exceeds safety limit",
                    v1.ranges.len()
                )));
            }
            let header_size = bincode::serialized_size(&v1)?;
            let payload_offset = align_up(header_size, BLOCK_SIZE as u64);
            let ops: Vec<DiffOp> = v1
                .ranges
                .into_iter()
                .map(|r| DiffOp::data(r.logical_offset, r.length))
                .collect();
            validate_ops(&ops, v1.target_size, false)?;

            Ok((
                Self {
                    magic: *LEGACY_MAGIC_V1,
                    version: 1,
                    compression: CompressionKind::None,
                    block_size: BLOCK_SIZE as u32,
                    target_size: v1.target_size,
                    base_size: Some(v1.base_size),
                    base_hash: None,
                    target_hash: None,
                    payload_hash: None,
                    ops,
                },
                payload_offset,
            ))
        } else {
            Err(CowDeltaError::InvalidFormat(
                "unrecognized magic bytes (expected COWDv2 or legacy BDIFFv1)".into(),
            ))
        }
    }
}

fn validate_ops(ops: &[DiffOp], target_size: u64, check_overlap: bool) -> Result<()> {
    for (i, op) in ops.iter().enumerate() {
        if op.length == 0 {
            return Err(CowDeltaError::InvalidFormat(format!(
                "op {i} has zero length"
            )));
        }
        let end = op.logical_offset.checked_add(op.length).ok_or_else(|| {
            CowDeltaError::InvalidFormat(format!(
                "op {i} range overflows u64 (offset {}, length {})",
                op.logical_offset, op.length
            ))
        })?;
        if end > target_size {
            return Err(CowDeltaError::InvalidFormat(format!(
                "op {i} range [{}, {}) exceeds target_size {target_size}",
                op.logical_offset, end
            )));
        }
    }

    if check_overlap && ops.len() > 1 {
        let mut ranges: Vec<(u64, u64)> = ops
            .iter()
            .map(|o| (o.logical_offset, o.end()))
            .collect();
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            if pair[1].0 < pair[0].1 {
                return Err(CowDeltaError::InvalidFormat(format!(
                    "ops overlap at offset {:#x}",
                    pair[1].0
                )));
            }
        }
    }

    Ok(())
}

pub fn is_cowdelta_file(reader: &mut (impl Read + Seek)) -> bool {
    let mut magic = [0u8; 8];
    let ok = reader.seek(SeekFrom::Start(0)).is_ok() && reader.read_exact(&mut magic).is_ok();
    let _ = reader.seek(SeekFrom::Start(0));
    ok && (&magic == LEGACY_MAGIC_V1 || &magic == MAGIC_V2)
}

pub fn align_up(value: u64, align: u64) -> u64 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    format!("{val:.1} {}", UNITS[idx])
}

pub fn hex_hash(hash: &[u8; 32]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_length_op() {
        let ops = vec![DiffOp::data(0, 0)];
        assert!(validate_ops(&ops, 4096, true).is_err());
    }

    #[test]
    fn rejects_op_past_target_size() {
        let ops = vec![DiffOp::data(4096, 1)];
        assert!(validate_ops(&ops, 4096, true).is_err());
    }

    #[test]
    fn rejects_offset_length_overflow() {
        let ops = vec![DiffOp::data(u64::MAX - 4, 100)];
        assert!(validate_ops(&ops, u64::MAX, true).is_err());
    }

    #[test]
    fn rejects_overlapping_ops() {
        let ops = vec![DiffOp::data(0, 100), DiffOp::hole(50, 100)];
        assert!(validate_ops(&ops, 4096, true).is_err());
    }

    #[test]
    fn allows_adjacent_and_hole_ops() {
        let ops = vec![
            DiffOp::data(0, 100),
            DiffOp::hole(100, 200),
            DiffOp::data(300, 100),
        ];
        assert!(validate_ops(&ops, 4096, true).is_ok());
    }

    #[test]
    fn legacy_mode_skips_overlap_check() {
        let ops = vec![DiffOp::data(0, 100), DiffOp::data(50, 100)];
        assert!(validate_ops(&ops, 4096, false).is_ok());
    }
}
