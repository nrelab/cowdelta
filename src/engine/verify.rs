use super::{VerifyOptions, STREAM_BUF_SIZE};
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::{hex_hash, CompressionKind, CowDeltaHeader, RangeKind};
use crate::fs_ops::hash_file;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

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
