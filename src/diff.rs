use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{DiffOp, MIN_BLOCK_SIZE};
use crate::fs_ops::{read_exact_at_retry, same_filesystem, sync_file};
use fiemap::{FiemapExtent, FiemapExtentFlags, FiemapExtentFlags as Flags};
use std::fs::File;
use std::path::Path;

/// Internal extent representation decoupled from the `fiemap` crate so the
/// comparison logic stays unit-testable.
#[derive(Debug, Clone)]
pub struct ExtentInfo {
    pub logical: u64,
    pub physical: u64,
    pub length: u64,
    pub flags: FiemapExtentFlags,
}

impl ExtentInfo {
    fn from_fiemap(e: &FiemapExtent) -> Self {
        Self {
            logical: e.fe_logical,
            physical: e.fe_physical,
            length: e.fe_length,
            flags: e.fe_flags,
        }
    }
}

fn to_extent_infos(extents: &[FiemapExtent]) -> Vec<ExtentInfo> {
    extents.iter().map(ExtentInfo::from_fiemap).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffStrategy {
    Auto,
    Fiemap,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsedStrategy {
    Fiemap,
    Content,
}

pub struct DiffPlan {
    pub ops: Vec<DiffOp>,
    pub strategy_used: UsedStrategy,
}

pub fn compute_diff_ops(
    target: &File,
    target_path: &Path,
    target_size: u64,
    base: Option<(&File, &Path, u64)>,
    strategy: DiffStrategy,
    block_size: u32,
) -> Result<DiffPlan> {
    if target_size == 0 {
        return Ok(DiffPlan {
            ops: Vec::new(),
            strategy_used: UsedStrategy::Content,
        });
    }

    match strategy {
        DiffStrategy::Content => {
            let ops = compute_content_ops(
                target,
                target_size,
                base.map(|(f, _, s)| (f, s)),
                block_size,
            )?;
            Ok(DiffPlan {
                ops,
                strategy_used: UsedStrategy::Content,
            })
        }
        DiffStrategy::Fiemap => {
            let ops = compute_fiemap_ops(target, target_path, target_size, base)?;
            Ok(DiffPlan {
                ops,
                strategy_used: UsedStrategy::Fiemap,
            })
        }
        DiffStrategy::Auto => {
            if let Some((base_file, _, _)) = base {
                if !same_filesystem(target, base_file)? {
                    let ops = compute_content_ops(
                        target,
                        target_size,
                        base.map(|(f, _, s)| (f, s)),
                        block_size,
                    )?;
                    return Ok(DiffPlan {
                        ops,
                        strategy_used: UsedStrategy::Content,
                    });
                }
            }

            match try_fiemap_auto(target, target_path, target_size, base) {
                Ok(Some(ops)) => Ok(DiffPlan {
                    ops,
                    strategy_used: UsedStrategy::Fiemap,
                }),
                Ok(None) => {
                    let ops = compute_content_ops(
                        target,
                        target_size,
                        base.map(|(f, _, s)| (f, s)),
                        block_size,
                    )?;
                    Ok(DiffPlan {
                        ops,
                        strategy_used: UsedStrategy::Content,
                    })
                }
                Err(e) => Err(e),
            }
        }
    }
}

fn try_fiemap_auto(
    target: &File,
    target_path: &Path,
    target_size: u64,
    base: Option<(&File, &Path, u64)>,
) -> Result<Option<Vec<DiffOp>>> {
    sync_file(target)?;
    let target_raw = match read_fiemap(target_path) {
        Ok(ext) => ext,
        Err(_) => return Ok(None),
    };
    validate_extents(&target_raw, target_path)?;

    // Inline/tail extents cannot be compared via fe_physical reliably
    if has_inline_or_tail(&target_raw) {
        return Ok(None);
    }

    let base_raw = if let Some((base_file, base_path, _)) = base {
        sync_file(base_file)?;
        let ext = match read_fiemap(base_path) {
            Ok(e) => e,
            Err(_) => return Ok(None),
        };
        validate_extents(&ext, base_path)?;
        if has_inline_or_tail(&ext) {
            return Ok(None);
        }
        // If no extents are SHARED at all, content-diffing can still deduplicate identical blocks
        if !target_raw
            .iter()
            .any(|e| e.fe_flags.contains(Flags::SHARED))
        {
            return Ok(None);
        }
        Some(ext)
    } else {
        None
    };

    Ok(Some(diff_extent_maps(
        to_extent_infos(&target_raw),
        target_size,
        base_raw.as_deref().map(to_extent_infos),
    )))
}

fn compute_fiemap_ops(
    target: &File,
    target_path: &Path,
    target_size: u64,
    base: Option<(&File, &Path, u64)>,
) -> Result<Vec<DiffOp>> {
    sync_file(target)?;
    let target_raw = read_fiemap(target_path)?;
    validate_extents(&target_raw, target_path)?;

    if has_inline_or_tail(&target_raw) {
        return Err(CowDeltaError::InvalidFormat(format!(
            "'{}' contains inline/tail extents; use --mode content or auto",
            target_path.display()
        )));
    }

    let base_raw = if let Some((base_file, base_path, _)) = base {
        if !same_filesystem(target, base_file)? {
            return Err(CowDeltaError::InvalidArgument(
                "fiemap mode requires target and base to reside on the same filesystem".into(),
            ));
        }
        sync_file(base_file)?;
        let ext = read_fiemap(base_path)?;
        validate_extents(&ext, base_path)?;
        if has_inline_or_tail(&ext) {
            return Err(CowDeltaError::InvalidFormat(format!(
                "'{}' contains inline/tail extents; use --mode content or auto",
                base_path.display()
            )));
        }
        Some(ext)
    } else {
        None
    };

    Ok(diff_extent_maps(
        to_extent_infos(&target_raw),
        target_size,
        base_raw.as_deref().map(to_extent_infos),
    ))
}

fn read_fiemap(path: &Path) -> Result<Vec<FiemapExtent>> {
    let mut extents: Vec<FiemapExtent> = fiemap::fiemap(path)
        .map_err(|e| io_ctx(path, e))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| io_ctx(path, e))?;
    extents.sort_by_key(|e| e.fe_logical);
    Ok(extents)
}

fn has_inline_or_tail(extents: &[FiemapExtent]) -> bool {
    extents
        .iter()
        .any(|e| e.fe_flags.intersects(Flags::DATA_INLINE | Flags::DATA_TAIL))
}

fn validate_extents(extents: &[FiemapExtent], path: &Path) -> Result<()> {
    let unsafe_flags = [
        (Flags::DELALLOC, "pending delayed allocations (DELALLOC)"),
        (Flags::NOT_ALIGNED, "unaligned extent (NOT_ALIGNED)"),
        (Flags::UNKNOWN, "unknown physical data location (UNKNOWN)"),
        (
            Flags::ENCODED,
            "encoded/compressed extent not supported (ENCODED)",
        ),
        (
            Flags::DATA_ENCRYPTED,
            "encrypted extent not supported (DATA_ENCRYPTED)",
        ),
    ];

    for extent in extents {
        for (flag, reason) in unsafe_flags {
            if extent.fe_flags.contains(flag) {
                return Err(CowDeltaError::UnsafeExtent {
                    path: path.to_path_buf(),
                    offset: extent.fe_logical,
                    reason: reason.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Core pure extent comparison logic (unit-testable without filesystem syscalls).
pub fn diff_extent_maps(
    target_raw: Vec<ExtentInfo>,
    target_size: u64,
    base_raw: Option<Vec<ExtentInfo>>,
) -> Vec<DiffOp> {
    // Exclude UNWRITTEN extents from data extents since they logically read as zeros (holes)
    let target_extents = clamp_and_filter_data_extents(target_raw, target_size);

    let Some(base_raw) = base_raw else {
        let ops: Vec<DiffOp> = target_extents
            .into_iter()
            .map(|e| DiffOp::data(e.logical, e.length))
            .collect();
        return coalesce_ops(ops);
    };

    let base_extents = clamp_and_filter_data_extents(base_raw, target_size);
    let mut ops = Vec::new();
    let extent_end = |e: &ExtentInfo| e.logical + e.length;

    // Pass 1: find all Data ranges in target that differ from base
    let mut i = 0;
    'target_loop: for t_ext in &target_extents {
        let mut cur_start = t_ext.logical;
        let mut cur_rem = t_ext.length;

        if !t_ext.flags.contains(Flags::SHARED) {
            ops.push(DiffOp::data(cur_start, cur_rem));
            continue;
        }

        while cur_rem > 0 {
            while i < base_extents.len() && extent_end(&base_extents[i]) <= cur_start {
                i += 1;
            }
            if i >= base_extents.len() {
                ops.push(DiffOp::data(cur_start, cur_rem));
                continue 'target_loop;
            }

            let b_ext = &base_extents[i];
            let b_start = b_ext.logical;
            let b_end = extent_end(b_ext);

            if b_start > cur_start {
                let gap = (b_start - cur_start).min(cur_rem);
                ops.push(DiffOp::data(cur_start, gap));
                cur_start += gap;
                cur_rem -= gap;
                if cur_rem == 0 {
                    continue 'target_loop;
                }
            }

            let overlap_start = cur_start.max(b_start);
            let overlap_end = (cur_start + cur_rem).min(b_end);
            if overlap_start >= overlap_end {
                ops.push(DiffOp::data(cur_start, cur_rem));
                continue 'target_loop;
            }

            let t_phys = t_ext.physical + (overlap_start - t_ext.logical);
            let b_phys = b_ext.physical + (overlap_start - b_ext.logical);
            let overlap_len = overlap_end - overlap_start;

            if t_phys != b_phys {
                ops.push(DiffOp::data(overlap_start, overlap_len));
            }

            cur_start = overlap_end;
            cur_rem -= overlap_len;
            if overlap_end == b_end {
                i += 1;
            }
        }
    }

    // Pass 2: find regions where base had data inside [0, target_size) but target has a sparse hole
    let mut j = 0;
    for b_ext in &base_extents {
        let mut cur = b_ext.logical;
        let b_end = extent_end(b_ext);

        while cur < b_end {
            while j < target_extents.len() && extent_end(&target_extents[j]) <= cur {
                j += 1;
            }
            if j >= target_extents.len() || target_extents[j].logical >= b_end {
                ops.push(DiffOp::hole(cur, b_end - cur));
                break;
            }

            let t_start = target_extents[j].logical;
            let t_end = extent_end(&target_extents[j]);

            if t_start > cur {
                ops.push(DiffOp::hole(cur, t_start - cur));
            }
            cur = t_end.min(b_end);
            if t_end <= b_end {
                j += 1;
            }
        }
    }

    coalesce_ops(ops)
}

fn clamp_and_filter_data_extents(extents: Vec<ExtentInfo>, max_size: u64) -> Vec<ExtentInfo> {
    let mut out: Vec<ExtentInfo> = extents
        .into_iter()
        .filter(|e| !e.flags.contains(Flags::UNWRITTEN))
        .filter_map(|mut e| {
            if e.logical >= max_size || e.length == 0 {
                return None;
            }
            e.length = e.length.min(max_size - e.logical);
            Some(e)
        })
        .collect();
    out.sort_by_key(|e| e.logical);
    out
}

/// Content-based block diffing (works on all filesystems and across devices).
fn compute_content_ops(
    target: &File,
    target_size: u64,
    base: Option<(&File, u64)>,
    block_size: u32,
) -> Result<Vec<DiffOp>> {
    let bsize = block_size.max(MIN_BLOCK_SIZE) as usize;
    let mut t_buf = vec![0u8; bsize];
    let mut b_buf = vec![0u8; bsize];
    let mut ops = Vec::new();
    let mut offset = 0u64;

    while offset < target_size {
        let len = ((target_size - offset) as usize).min(bsize);
        read_exact_at_retry(target, &mut t_buf[..len], offset)?;
        let t_slice = &t_buf[..len];
        let t_is_zero = t_slice.iter().all(|&b| b == 0);

        if let Some((base_file, base_size)) = base {
            if offset < base_size {
                let b_len = ((base_size - offset) as usize).min(len);
                read_exact_at_retry(base_file, &mut b_buf[..b_len], offset)?;
                // Zero-pad if base ended mid-block before target
                b_buf[b_len..len].fill(0);
                let b_slice = &b_buf[..len];

                if t_slice == b_slice {
                    offset += len as u64;
                    continue;
                }
            } else if t_is_zero {
                // Past base EOF: new file is already zero-extended by set_len
                offset += len as u64;
                continue;
            }
        } else if t_is_zero {
            offset += len as u64;
            continue;
        }

        if t_is_zero {
            ops.push(DiffOp::hole(offset, len as u64));
        } else {
            ops.push(DiffOp::data(offset, len as u64));
        }
        offset += len as u64;
    }

    Ok(coalesce_ops(ops))
}

pub fn coalesce_ops(mut ops: Vec<DiffOp>) -> Vec<DiffOp> {
    ops.retain(|op| op.length > 0);
    ops.sort_by_key(|op| op.logical_offset);

    let mut merged: Vec<DiffOp> = Vec::with_capacity(ops.len());
    for op in ops {
        if let Some(last) = merged.last_mut() {
            if last.kind == op.kind && last.end() == op.logical_offset {
                last.length += op.length;
                continue;
            }
        }
        merged.push(op);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(logical: u64, physical: u64, length: u64, shared: bool) -> ExtentInfo {
        ExtentInfo {
            logical,
            physical,
            length,
            flags: if shared {
                Flags::SHARED
            } else {
                Flags::empty()
            },
        }
    }

    #[test]
    fn clamps_unaligned_eof_extent() {
        let target = vec![ext(0, 1000, 8192, false)];
        let ops = diff_extent_maps(target, 5000, None);
        assert_eq!(ops, vec![DiffOp::data(0, 5000)]);
    }

    #[test]
    fn detects_sparse_hole_punched_in_target() {
        let base = vec![ext(0, 10000, 8192, true)];
        let target = vec![ext(0, 10000, 4096, true)];
        let ops = diff_extent_maps(target, 8192, Some(base));
        assert_eq!(ops, vec![DiffOp::hole(4096, 4096)]);
    }

    #[test]
    fn handles_partial_shared_overlap_and_coalesces() {
        let base = vec![ext(0, 1000, 4096, true), ext(4096, 9000, 4096, true)];
        let target = vec![
            ext(0, 1000, 4096, true),
            ext(4096, 5000, 4096, true),
            ext(8192, 6000, 4096, false),
        ];
        let ops = diff_extent_maps(target, 12288, Some(base));
        assert_eq!(ops, vec![DiffOp::data(4096, 8192)]);
    }
}
