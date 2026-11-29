use crate::error::Result;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};

const IO_BUF_SIZE: usize = 256 * 1024;

#[cfg(target_os = "linux")]
use nix::errno::Errno;
#[cfg(target_os = "linux")]
use nix::fcntl::copy_file_range;

pub fn sync_file(file: &File) -> Result<()> {
    file.sync_all()?;
    Ok(())
}

pub fn same_filesystem(a: &File, b: &File) -> Result<bool> {
    Ok(a.metadata()?.dev() == b.metadata()?.dev())
}

/// Attempts an O(1) CoW reflink clone via FICLONE, falling back to sparse-aware copy.
pub fn clone_or_copy_base(src: &File, dst: &File, total_len: u64) -> Result<bool> {
    #[cfg(target_os = "linux")]
    {
        // Linux FICLONE ioctl number: _IOW(0x94, 9, int)
        const FICLONE: u64 = 0x4004_9409;
        let rc = unsafe { nix::libc::ioctl(dst.as_raw_fd(), FICLONE as _, src.as_raw_fd()) };
        if rc == 0 {
            return Ok(true);
        }
    }

    // Fallback: sparse-preserving block copy
    dst.set_len(total_len)?;
    let mut buf = vec![0u8; IO_BUF_SIZE];
    let mut offset = 0u64;
    while offset < total_len {
        let to_read = ((total_len - offset) as usize).min(buf.len());
        let n = read_at_retry(src, &mut buf[..to_read], offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "unexpected EOF while copying base file",
            )
            .into());
        }
        // Preserve sparseness: skip all-zero blocks since dst was sized via set_len
        if !buf[..n].iter().all(|&b| b == 0) {
            dst.write_all_at(&buf[..n], offset)?;
        }
        offset += n as u64;
    }

    Ok(false)
}

/// Punches a sparse hole if supported by the filesystem, otherwise writes zeros.
pub fn punch_hole_or_zero(file: &File, offset: u64, length: u64) -> Result<()> {
    if length == 0 {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let mode = nix::libc::FALLOC_FL_PUNCH_HOLE | nix::libc::FALLOC_FL_KEEP_SIZE;
        let rc = unsafe {
            nix::libc::fallocate(
                file.as_raw_fd(),
                mode,
                offset as nix::libc::off_t,
                length as nix::libc::off_t,
            )
        };
        if rc == 0 {
            return Ok(());
        }
    }

    let zeros = vec![0u8; IO_BUF_SIZE.min(length as usize)];
    let mut written = 0u64;
    while written < length {
        let chunk = ((length - written) as usize).min(zeros.len());
        file.write_all_at(&zeros[..chunk], offset + written)?;
        written += chunk as u64;
    }
    Ok(())
}

/// Resilient range copy: tries `copy_file_range` with EINTR retries (Linux),
/// falling back to pread/pwrite on cross-fs or unsupported filesystems.
#[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
pub fn copy_range_resilient(
    src: &File,
    mut src_offset: Option<&mut i64>,
    dst: &File,
    mut dst_offset: Option<&mut i64>,
    length: u64,
) -> Result<u64> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut copied_total = 0u64;

    while copied_total < length {
        let chunk = (length - copied_total).min(usize::MAX as u64) as usize;

        #[cfg(target_os = "linux")]
        match copy_file_range(
            src,
            src_offset.as_deref_mut(),
            dst,
            dst_offset.as_deref_mut(),
            chunk,
        ) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    format!(
                        "unexpected EOF during copy_file_range: copied {copied_total}/{length}"
                    ),
                )
                .into());
            }
            Ok(n) => {
                copied_total += n as u64;
                continue;
            }
            Err(Errno::EINTR) => continue,
            Err(Errno::EXDEV | Errno::EOPNOTSUPP | Errno::ENOSYS | Errno::EINVAL) => {
                return copy_fallback(
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    length - copied_total,
                    copied_total,
                );
            }
            Err(e) => return Err(std::io::Error::from(e).into()),
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = chunk;
            return copy_fallback(
                src,
                src_offset,
                dst,
                dst_offset,
                length - copied_total,
                copied_total,
            );
        }
    }

    Ok(copied_total)
}

fn copy_fallback(
    mut src: &File,
    mut src_offset: Option<&mut i64>,
    mut dst: &File,
    mut dst_offset: Option<&mut i64>,
    remaining: u64,
    already_copied: u64,
) -> Result<u64> {
    let mut buf = vec![0u8; IO_BUF_SIZE];
    let mut done = 0u64;

    while done < remaining {
        let want = ((remaining - done) as usize).min(buf.len());
        let n = match src_offset.as_deref_mut() {
            Some(off) => {
                let n = read_at_retry(src, &mut buf[..want], *off as u64)?;
                *off += n as i64;
                n
            }
            None => read_retry(&mut src, &mut buf[..want])?,
        };
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                format!(
                    "unexpected EOF during fallback copy: copied {}/{}",
                    already_copied + done,
                    already_copied + remaining
                ),
            )
            .into());
        }

        match dst_offset.as_deref_mut() {
            Some(off) => {
                dst.write_all_at(&buf[..n], *off as u64)?;
                *off += n as i64;
            }
            None => dst.write_all(&buf[..n])?,
        }
        done += n as u64;
    }

    Ok(already_copied + done)
}

pub fn read_at_retry(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    loop {
        match file.read_at(buf, offset) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

pub fn read_exact_at_retry(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = read_at_retry(file, buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn read_retry<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match reader.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

pub fn hash_file(file: &File, size: u64) -> Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; IO_BUF_SIZE];
    let mut offset = 0u64;

    while offset < size {
        let want = ((size - offset) as usize).min(buf.len());
        let n = read_at_retry(file, &mut buf[..want], offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "unexpected EOF while hashing file",
            )
            .into());
        }
        hasher.update(&buf[..n]);
        offset += n as u64;
    }

    Ok(*hasher.finalize().as_bytes())
}
