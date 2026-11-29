use crate::diff::{compute_diff_ops, DiffStrategy};
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{
    format_size, hex_hash, is_cowdelta_file, CompressionKind, CowDeltaHeader, DiffOp, RangeKind,
    MAX_BLOCK_SIZE, MIN_BLOCK_SIZE,
};
use crate::fs_ops::{
    clone_or_copy_base, copy_range_resilient, hash_file, punch_hole_or_zero, read_exact_at_retry,
};
use serde::Serialize;
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const STREAM_BUF_SIZE: usize = 256 * 1024;

pub struct CreateOptions {
    pub output: PathBuf,
    pub target: PathBuf,
    pub base: Option<PathBuf>,
    pub strategy: DiffStrategy,
    pub compression: CompressionKind,
    pub block_size: u32,
    pub compute_hashes: bool,
    pub dry_run: bool,
    pub force: bool,
}

pub struct ApplyOptions {
    pub input: PathBuf,
    pub target: PathBuf,
    pub base: Option<PathBuf>,
    pub verify_hashes: bool,
    pub dry_run: bool,
    pub force: bool,
}

pub struct VerifyOptions {
    pub input: PathBuf,
    pub base: Option<PathBuf>,
    pub target: Option<PathBuf>,
}

pub struct ViewOptions {
    pub input: PathBuf,
    pub offset: Option<u64>,
    pub window: u64,
    pub json: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    ctime: i64,
}

fn file_stamp(path: &Path) -> Result<FileStamp> {
    let md = std::fs::metadata(path).map_err(|e| io_ctx(path, e))?;
    Ok(FileStamp {
        dev: md.dev(),
        ino: md.ino(),
        size: md.len(),
        mtime: md.mtime(),
        ctime: md.ctime(),
    })
}

fn check_unmodified(path: &Path, before: FileStamp) -> Result<()> {
    if file_stamp(path)? != before {
        return Err(CowDeltaError::SourceModified(path.to_path_buf()));
    }
    Ok(())
}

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

fn persist_output(tmp: NamedTempFile, dest: &Path, force: bool) -> Result<()> {
    let res = if force {
        tmp.persist(dest)
    } else {
        tmp.persist_noclobber(dest)
    };
    match res {
        Ok(_) => {
            sync_parent_dir(dest);
            Ok(())
        }
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
            Err(CowDeltaError::TargetExists(dest.to_path_buf()))
        }
        Err(e) => Err(io_ctx(dest, e.error)),
    }
}

fn sync_parent_dir(dest: &Path) {
    if let Some(dir) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(dir_file) = File::open(dir) {
            let _ = dir_file.sync_all();
        }
    }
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

pub fn verify_diff(opts: VerifyOptions) -> Result<()> {
    let mut diff_in = File::open(&opts.input).map_err(|e| io_ctx(&opts.input, e))?;
    let (header, payload_offset) = CowDeltaHeader::read_from(&mut diff_in)?;

    diff_in.seek(SeekFrom::Start(payload_offset))?;
    let expected_data_len: u64 = header
        .ops
        .iter()
        .filter(|o| o.kind == RangeKind::Data)
        .map(|o| o.length)
        .sum();

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut seen = 0u64;

    let mut reader: Box<dyn Read> = match header.compression {
        CompressionKind::None => Box::new(BufReader::with_capacity(STREAM_BUF_SIZE, &mut diff_in)),
        CompressionKind::Zstd => {
            Box::new(zstd::stream::Decoder::new(BufReader::new(&mut diff_in))?)
        }
    };

    while seen < expected_data_len {
        let want = ((expected_data_len - seen) as usize).min(buf.len());
        reader.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        seen += want as u64;
    }

    let mut probe = [0u8; 1];
    match reader.read(&mut probe) {
        Ok(0) => {}
        Ok(_) => {
            return Err(CowDeltaError::InvalidFormat(
                "trailing data after payload".into(),
            ))
        }
        Err(e) => return Err(e.into()),
    }

    let mut checks_performed: Vec<&str> = Vec::new();

    if let Some(expected_payload) = header.payload_hash {
        let actual = *hasher.finalize().as_bytes();
        if actual != expected_payload {
            return Err(CowDeltaError::ChecksumMismatch {
                kind: "payload",
                expected: hex_hash(&expected_payload),
                actual: hex_hash(&actual),
            });
        }
        checks_performed.push("payload hash");
    }

    if let Some(base_path) = &opts.base {
        let base_file = File::open(base_path).map_err(|e| io_ctx(base_path, e))?;
        let base_len = base_file
            .metadata()
            .map_err(|e| io_ctx(base_path, e))?
            .len();
        if let Some(expected_len) = header.base_size {
            if base_len != expected_len {
                return Err(CowDeltaError::BaseSizeMismatch {
                    expected: expected_len,
                    actual: base_len,
                });
            }
        }
        if let Some(expected_hash) = header.base_hash {
            let actual = hash_file(&base_file, base_len)?;
            if actual != expected_hash {
                return Err(CowDeltaError::ChecksumMismatch {
                    kind: "base",
                    expected: hex_hash(&expected_hash),
                    actual: hex_hash(&actual),
                });
            }
            checks_performed.push("base hash");
        }
    }

    if let Some(target_path) = &opts.target {
        let target_file = File::open(target_path).map_err(|e| io_ctx(target_path, e))?;
        let target_len = target_file
            .metadata()
            .map_err(|e| io_ctx(target_path, e))?
            .len();
        if target_len != header.target_size {
            return Err(CowDeltaError::InvalidFormat(format!(
                "target size mismatch: expected {}, got {}",
                header.target_size, target_len
            )));
        }
        if let Some(expected_hash) = header.target_hash {
            let actual = hash_file(&target_file, target_len)?;
            if actual != expected_hash {
                return Err(CowDeltaError::ChecksumMismatch {
                    kind: "target",
                    expected: hex_hash(&expected_hash),
                    actual: hex_hash(&actual),
                });
            }
            checks_performed.push("target hash");
        }
    }

    if checks_performed.is_empty() {
        println!(
            "Verification OK: v{} cowdelta (payload decoded; no checksum hashes stored)",
            header.version
        );
    } else {
        println!(
            "Verification OK: v{} cowdelta ({} verified)",
            header.version,
            checks_performed.join(", ")
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct ViewJson {
    file: String,
    version: u16,
    compression: CompressionKind,
    target_size: u64,
    base_size: Option<u64>,
    data_bytes: u64,
    hole_bytes: u64,
    ops: Vec<DiffOp>,
}

pub fn view_file(opts: ViewOptions) -> Result<()> {
    let mut file = File::open(&opts.input).map_err(|e| io_ctx(&opts.input, e))?;

    if is_cowdelta_file(&mut file) {
        let (header, _) = CowDeltaHeader::read_from(&mut file)?;
        let filtered_ops: Vec<DiffOp> = match opts.offset {
            Some(off) => {
                let lo = off.saturating_sub(opts.window);
                let hi = off.saturating_add(opts.window);
                header
                    .ops
                    .iter()
                    .copied()
                    .filter(|op| op.end() > lo && op.logical_offset <= hi)
                    .collect()
            }
            None => header.ops.clone(),
        };

        let data_bytes: u64 = header
            .ops
            .iter()
            .filter(|o| o.kind == RangeKind::Data)
            .map(|o| o.length)
            .sum();
        let hole_bytes: u64 = header
            .ops
            .iter()
            .filter(|o| o.kind == RangeKind::Hole)
            .map(|o| o.length)
            .sum();

        if opts.json {
            let out = ViewJson {
                file: opts.input.display().to_string(),
                version: header.version,
                compression: header.compression,
                target_size: header.target_size,
                base_size: header.base_size,
                data_bytes,
                hole_bytes,
                ops: filtered_ops,
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&out)
                    .map_err(|e| CowDeltaError::InvalidFormat(e.to_string()))?
            );
            return Ok(());
        }

        println!("CowDelta File: {}", opts.input.display());
        println!(
            "Format: v{} | Compression: {:?} | Block size: {} B",
            header.version, header.compression, header.block_size
        );
        println!("Target size: {}", format_size(header.target_size));
        if let Some(bs) = header.base_size {
            println!("Base size:   {}", format_size(bs));
        }
        println!(
            "Ops: {} (Data: {}, Holes: {})",
            header.ops.len(),
            format_size(data_bytes),
            format_size(hole_bytes)
        );
        if let Some(h) = &header.target_hash {
            println!("Target BLAKE3: {}", hex_hash(h));
        }

        println!("\nOperations (showing {}):", filtered_ops.len());
        for (i, op) in filtered_ops.iter().enumerate() {
            println!(
                "  {i}: [{:?}] offset={:#x} length={:#x} ({})",
                op.kind,
                op.logical_offset,
                op.length,
                format_size(op.length)
            );
        }
    } else {
        let fiemap_result = fiemap::fiemap(&opts.input)
            .map_err(|e| io_ctx(&opts.input, e))?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| io_ctx(&opts.input, e));

        let extents = match fiemap_result {
            Ok(mut extents) => {
                extents.sort_by_key(|e| e.fe_logical);
                extents
            }
            Err(e) => {
                // fiemap is Linux-only; degrade to basic metadata on other platforms
                println!("Regular File: {}", opts.input.display());
                println!("fiemap unavailable: {e}");
                if let Ok(md) = file.metadata() {
                    println!("Size: {}", format_size(md.len()));
                }
                return Ok(());
            }
        };

        let filtered: Vec<_> = match opts.offset {
            Some(off) => {
                let lo = off.saturating_sub(opts.window);
                let hi = off.saturating_add(opts.window);
                extents
                    .into_iter()
                    .filter(|e| (e.fe_logical + e.fe_length) > lo && e.fe_logical <= hi)
                    .collect()
            }
            None => extents,
        };

        println!("Regular File: {}", opts.input.display());
        println!("Matching Extents: {}", filtered.len());
        for (i, ext) in filtered.iter().enumerate() {
            println!(
                "  {i}: logical={:#x} physical={:#x} length={:#x} ({}) flags={:?}",
                ext.fe_logical,
                ext.fe_physical,
                ext.fe_length,
                format_size(ext.fe_length),
                ext.fe_flags
            );
        }
    }

    Ok(())
}
