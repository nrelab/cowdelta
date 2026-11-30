use super::{persist_output, ApplyOptions, STREAM_BUF_SIZE};
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{format_size, hex_hash, CompressionKind, CowDeltaHeader, DiffOp, RangeKind};
use crate::fs_ops::{clone_or_copy_base, copy_range_resilient, hash_file, punch_hole_or_zero};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::Path;
use tempfile::NamedTempFile;

pub fn apply_diff(opts: ApplyOptions) -> Result<()> {
    if !opts.dry_run && opts.target.exists() && !opts.force {
        return Err(CowDeltaError::TargetExists(opts.target));
    }

    let mut diff_in = File::open(&opts.input).map_err(|e| io_ctx(&opts.input, e))?;
    let (header, payload_offset) = CowDeltaHeader::read_from(&mut diff_in)?;

    if let Some(base_path) = &opts.base {
        let base_file = File::open(base_path).map_err(|e| io_ctx(base_path, e))?;
        let actual_len = base_file
            .metadata()
            .map_err(|e| io_ctx(base_path, e))?
            .len();
        if let Some(expected_len) = header.base_size {
            if actual_len != expected_len {
                return Err(CowDeltaError::BaseSizeMismatch {
                    expected: expected_len,
                    actual: actual_len,
                });
            }
        }
        if opts.verify_hashes {
            if let Some(expected_hash) = header.base_hash {
                let actual_hash = hash_file(&base_file, actual_len)?;
                if actual_hash != expected_hash {
                    return Err(CowDeltaError::ChecksumMismatch {
                        kind: "base",
                        expected: hex_hash(&expected_hash),
                        actual: hex_hash(&actual_hash),
                    });
                }
            }
        }
    }

    if opts.dry_run {
        println!(
            "Dry-run: would apply v{} diff ({} ops) -> {} ({})",
            header.version,
            header.ops.len(),
            opts.target.display(),
            format_size(header.target_size)
        );
        return Ok(());
    }

    let parent = opts
        .target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = NamedTempFile::new_in(parent).map_err(|e| io_ctx(parent, e))?;

    if let Some(base_path) = &opts.base {
        let base_file = File::open(base_path).map_err(|e| io_ctx(base_path, e))?;
        let base_len = base_file
            .metadata()
            .map_err(|e| io_ctx(base_path, e))?
            .len();
        let reflinked = clone_or_copy_base(&base_file, tmp.as_file(), base_len)?;
        if base_len != header.target_size {
            tmp.as_file().set_len(header.target_size)?;
        }
        println!(
            "Initialized target from base ({})",
            if reflinked {
                "FICLONE reflink"
            } else {
                "sparse copy"
            }
        );
    } else {
        tmp.as_file().set_len(header.target_size)?;
    }

    diff_in.seek(SeekFrom::Start(payload_offset))?;
    let actual_payload_hash = apply_payload(
        &mut diff_in,
        tmp.as_file(),
        &header.ops,
        header.compression,
        opts.verify_hashes && header.payload_hash.is_some(),
    )?;

    if opts.verify_hashes {
        if let (Some(expected), Some(actual)) = (header.payload_hash, actual_payload_hash) {
            if actual != expected {
                return Err(CowDeltaError::ChecksumMismatch {
                    kind: "payload",
                    expected: hex_hash(&expected),
                    actual: hex_hash(&actual),
                });
            }
        }
        if let Some(expected_target) = header.target_hash {
            let actual_target = hash_file(tmp.as_file(), header.target_size)?;
            if actual_target != expected_target {
                return Err(CowDeltaError::ChecksumMismatch {
                    kind: "target",
                    expected: hex_hash(&expected_target),
                    actual: hex_hash(&actual_target),
                });
            }
        }
    }

    tmp.as_file().sync_all()?;
    persist_output(tmp, &opts.target, opts.force)?;

    println!(
        "Applied {} -> {}",
        opts.input.display(),
        opts.target.display()
    );
    Ok(())
}

fn apply_payload(
    diff_in: &mut File,
    target: &File,
    ops: &[DiffOp],
    compression: CompressionKind,
    compute_hash: bool,
) -> Result<Option<[u8; 32]>> {
    let mut hasher = compute_hash.then(blake3::Hasher::new);

    match compression {
        CompressionKind::None if !compute_hash => {
            for op in ops {
                match op.kind {
                    RangeKind::Data => {
                        let mut off_out = op.logical_offset as i64;
                        copy_range_resilient(diff_in, None, target, Some(&mut off_out), op.length)?;
                    }
                    RangeKind::Hole => {
                        punch_hole_or_zero(target, op.logical_offset, op.length)?;
                    }
                }
            }
        }
        CompressionKind::None => {
            let mut reader = BufReader::with_capacity(STREAM_BUF_SIZE, diff_in);
            read_and_apply_stream(&mut reader, target, ops, hasher.as_mut())?;
        }
        CompressionKind::Zstd => {
            let mut decoder = zstd::stream::Decoder::new(BufReader::new(diff_in))?;
            read_and_apply_stream(&mut decoder, target, ops, hasher.as_mut())?;
        }
    }

    Ok(hasher.map(|h| *h.finalize().as_bytes()))
}

fn read_and_apply_stream<R: Read>(
    reader: &mut R,
    target: &File,
    ops: &[DiffOp],
    mut hasher: Option<&mut blake3::Hasher>,
) -> Result<()> {
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    for op in ops {
        match op.kind {
            RangeKind::Hole => punch_hole_or_zero(target, op.logical_offset, op.length)?,
            RangeKind::Data => {
                let mut rem = op.length;
                let mut off = op.logical_offset;
                while rem > 0 {
                    let want = (rem as usize).min(buf.len());
                    reader.read_exact(&mut buf[..want])?;
                    if let Some(h) = hasher.as_deref_mut() {
                        h.update(&buf[..want]);
                    }
                    target.write_all_at(&buf[..want], off)?;
                    off += want as u64;
                    rem -= want as u64;
                }
            }
        }
    }
    Ok(())
}
