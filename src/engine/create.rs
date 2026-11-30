use super::{check_unmodified, file_stamp, persist_output, CreateOptions, STREAM_BUF_SIZE};
use crate::diff::compute_diff_ops;
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{
    format_size, CompressionKind, CowDeltaHeader, DiffOp, RangeKind, MAX_BLOCK_SIZE, MIN_BLOCK_SIZE,
};
use crate::fs_ops::{copy_range_resilient, hash_file, read_exact_at_retry};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;

pub fn create_diff(opts: CreateOptions) -> Result<()> {
    if !(MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&opts.block_size) {
        return Err(CowDeltaError::InvalidArgument(format!(
            "block size {} outside supported range {}..={}",
            opts.block_size, MIN_BLOCK_SIZE, MAX_BLOCK_SIZE
        )));
    }
    if !opts.dry_run && opts.output.exists() && !opts.force {
        return Err(CowDeltaError::TargetExists(opts.output));
    }

    let target_file = File::open(&opts.target).map_err(|e| io_ctx(&opts.target, e))?;
    let target_size = target_file
        .metadata()
        .map_err(|e| io_ctx(&opts.target, e))?
        .len();
    let target_stamp = file_stamp(&opts.target)?;

    let base_opened = match &opts.base {
        Some(base_path) => {
            let f = File::open(base_path).map_err(|e| io_ctx(base_path, e))?;
            let len = f.metadata().map_err(|e| io_ctx(base_path, e))?.len();
            let stamp = file_stamp(base_path)?;
            Some((f, base_path.as_path(), len, stamp))
        }
        None => None,
    };

    let plan = compute_diff_ops(
        &target_file,
        &opts.target,
        target_size,
        base_opened.as_ref().map(|(f, p, l, _)| (f, *p, *l)),
        opts.strategy,
        opts.block_size,
    )?;

    let data_bytes: u64 = plan
        .ops
        .iter()
        .filter(|o| o.kind == RangeKind::Data)
        .map(|o| o.length)
        .sum();
    let hole_bytes: u64 = plan
        .ops
        .iter()
        .filter(|o| o.kind == RangeKind::Hole)
        .map(|o| o.length)
        .sum();

    println!(
        "Strategy: {:?} | Target: {} | Diff Data: {} ({} ops) | Holes: {}",
        plan.strategy_used,
        format_size(target_size),
        format_size(data_bytes),
        plan.ops.len(),
        format_size(hole_bytes),
    );

    if opts.dry_run {
        println!("Dry-run enabled; no output file written.");
        return Ok(());
    }

    let base_hash = if opts.compute_hashes {
        match &base_opened {
            Some((bf, _, blen, _)) => Some(hash_file(bf, *blen)?),
            None => None,
        }
    } else {
        None
    };

    let target_hash = if opts.compute_hashes {
        Some(hash_file(&target_file, target_size)?)
    } else {
        None
    };

    let placeholder_payload_hash = if opts.compute_hashes {
        Some([0u8; 32])
    } else {
        None
    };

    let mut header = CowDeltaHeader::new_v2(
        opts.compression,
        opts.block_size,
        target_size,
        base_opened.as_ref().map(|(_, _, l, _)| *l),
        base_hash,
        target_hash,
        placeholder_payload_hash,
        plan.ops,
    );

    let parent = opts
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| io_ctx(parent, e))?;

    let payload_offset = header.write_padded(tmp.as_file_mut())?;
    tmp.as_file_mut().seek(SeekFrom::Start(payload_offset))?;

    let payload_hash = write_payload(
        &target_file,
        tmp.as_file_mut(),
        &header.ops,
        opts.compression,
        opts.compute_hashes,
    )?;

    if opts.compute_hashes {
        header.payload_hash = payload_hash;
        // Overwrite header in-place; serialized size is unchanged since Option<[u8; 32]> is fixed-size.
        header.write_padded(tmp.as_file_mut())?;
    }

    check_unmodified(&opts.target, target_stamp)?;
    if let Some((_, bp, _, bs)) = &base_opened {
        check_unmodified(bp, *bs)?;
    }

    tmp.as_file().sync_all()?;
    persist_output(tmp, &opts.output, opts.force)?;

    println!("Created cowdelta diff at {}", opts.output.display());
    Ok(())
}

fn write_payload(
    target: &File,
    out: &mut File,
    ops: &[DiffOp],
    compression: CompressionKind,
    compute_hash: bool,
) -> Result<Option<[u8; 32]>> {
    let mut hasher = compute_hash.then(blake3::Hasher::new);
    let data_ops = ops.iter().filter(|o| o.kind == RangeKind::Data);

    match compression {
        CompressionKind::None if !compute_hash => {
            for op in data_ops {
                let mut off_in = op.logical_offset as i64;
                copy_range_resilient(target, Some(&mut off_in), out, None, op.length)?;
            }
        }
        CompressionKind::None => {
            let mut buf = vec![0u8; STREAM_BUF_SIZE];
            for op in data_ops {
                stream_range(target, op, &mut buf, |chunk| {
                    if let Some(h) = &mut hasher {
                        h.update(chunk);
                    }
                    out.write_all(chunk)?;
                    Ok(())
                })?;
            }
            out.flush()?;
        }
        CompressionKind::Zstd => {
            let mut encoder = zstd::stream::Encoder::new(out, 3)?;
            let mut buf = vec![0u8; STREAM_BUF_SIZE];
            for op in data_ops {
                stream_range(target, op, &mut buf, |chunk| {
                    if let Some(h) = &mut hasher {
                        h.update(chunk);
                    }
                    encoder.write_all(chunk)?;
                    Ok(())
                })?;
            }
            encoder.finish()?;
        }
    }

    Ok(hasher.map(|h| *h.finalize().as_bytes()))
}

fn stream_range(
    file: &File,
    op: &DiffOp,
    buf: &mut [u8],
    mut sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut rem = op.length;
    let mut offset = op.logical_offset;
    while rem > 0 {
        let n = (rem as usize).min(buf.len());
        read_exact_at_retry(file, &mut buf[..n], offset)?;
        sink(&buf[..n])?;
        offset += n as u64;
        rem -= n as u64;
    }
    Ok(())
}
