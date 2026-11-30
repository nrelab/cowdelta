mod apply;
mod create;
mod verify;
mod view;

pub use apply::apply_diff;
pub use create::create_diff;
pub use verify::verify_diff;
pub use view::view_file;

use crate::diff::DiffStrategy;
use crate::error::{io_ctx, CowDeltaError, Result};
use crate::format::CompressionKind;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub(crate) const STREAM_BUF_SIZE: usize = 256 * 1024;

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
pub(crate) struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    ctime: i64,
}

pub(crate) fn file_stamp(path: &Path) -> Result<FileStamp> {
    let md = std::fs::metadata(path).map_err(|e| io_ctx(path, e))?;
    Ok(FileStamp {
        dev: md.dev(),
        ino: md.ino(),
        size: md.len(),
        mtime: md.mtime(),
        ctime: md.ctime(),
    })
}

pub(crate) fn check_unmodified(path: &Path, before: FileStamp) -> Result<()> {
    if file_stamp(path)? != before {
        return Err(CowDeltaError::SourceModified(path.to_path_buf()));
    }
    Ok(())
}

pub(crate) fn persist_output(tmp: NamedTempFile, dest: &Path, force: bool) -> Result<()> {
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
