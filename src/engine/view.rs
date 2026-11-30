use super::ViewOptions;
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{
    format_size, hex_hash, is_cowdelta_file, CompressionKind, CowDeltaHeader, DiffOp, RangeKind,
};
use serde::Serialize;
use std::fs::File;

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
