use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn cowdelta_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cowdelta"))
}

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cowdelta-test-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, data: &[u8]) {
    let mut f = File::create(path).unwrap();
    f.write_all(data).unwrap();
    f.sync_all().unwrap();
}

fn read_file(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn run_ok(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "command failed: {:?}\nstdout: {}\nstderr: {}",
        cmd,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

#[test]
fn content_mode_roundtrip_with_base() {
    let dir = tmpdir("roundtrip");
    let base = dir.join("base.bin");
    let target = dir.join("target.bin");
    let diff = dir.join("out.cowdelta");
    let applied = dir.join("applied.bin");

    let base_data = pattern(1 << 20, 1);
    let mut target_data = base_data.clone();
    // Mutate a few regions
    for i in (0..target_data.len()).step_by(65536) {
        target_data[i] ^= 0xFF;
    }
    target_data[5000..9000].copy_from_slice(&pattern(4000, 77));
    write_file(&base, &base_data);
    write_file(&target, &target_data);

    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--base", base.to_str().unwrap(),
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply", "--base", base.to_str().unwrap(),
        diff.to_str().unwrap(), applied.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "verify", "--base", base.to_str().unwrap(), "--target", applied.to_str().unwrap(),
        diff.to_str().unwrap(),
    ]));

    assert_eq!(read_file(&applied), target_data);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unaligned_size_roundtrip() {
    let dir = tmpdir("unaligned");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    let data = pattern(5000, 9); // not block-aligned
    write_file(&target, &data);

    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--no-hash",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply", "--no-verify", diff.to_str().unwrap(), applied.to_str().unwrap(),
    ]));

    assert_eq!(read_file(&applied), data);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn sparse_zero_regions_become_holes() {
    let dir = tmpdir("sparse");
    let target = dir.join("s.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    // 1 MiB file: first 4 KiB data, rest zeros (sparse-looking via set_len)
    let mut f = File::create(&target).unwrap();
    f.write_all(&pattern(4096, 3)).unwrap();
    f.set_len(1 << 20).unwrap();
    f.sync_all().unwrap();
    drop(f);

    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--no-hash",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply", "--no-verify", diff.to_str().unwrap(), applied.to_str().unwrap(),
    ]));

    let applied_data = read_file(&applied);
    assert_eq!(applied_data.len(), 1 << 20);
    assert_eq!(&applied_data[..4096], &pattern(4096, 3));
    assert!(applied_data[4096..].iter().all(|&b| b == 0));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_refuses_existing_target_without_force() {
    let dir = tmpdir("exists");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    write_file(&target, &pattern(8192, 1));
    write_file(&applied, b"pre-existing");

    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--no-hash",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));

    let out = cowdelta_bin()
        .args(["apply", "--no-verify", diff.to_str().unwrap(), applied.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn wrong_base_is_rejected() {
    let dir = tmpdir("wrongbase");
    let base = dir.join("base.bin");
    let wrong_base = dir.join("wrong.bin");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    write_file(&base, &pattern(65536, 1));
    write_file(&wrong_base, &pattern(65536, 2));
    write_file(&target, &pattern(65536, 3));

    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--base", base.to_str().unwrap(),
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));

    let out = cowdelta_bin()
        .args([
            "apply", "--base", wrong_base.to_str().unwrap(),
            diff.to_str().unwrap(), applied.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("mismatch"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn view_detects_cowdelta_by_magic_and_json_works() {
    let dir = tmpdir("view");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");

    write_file(&target, &pattern(32768, 5));
    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--no-hash",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));

    // File has no .cowdelta extension requirement; magic detection should kick in.
    let renamed = dir.join("payload.bin");
    fs::rename(&diff, &renamed).unwrap();

    let out = cowdelta_bin()
        .args(["view", "--json", renamed.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["version"], 2);
    assert_eq!(json["target_size"], 32768);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn zstd_compressed_roundtrip() {
    let dir = tmpdir("zstd");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    write_file(&target, &pattern(1 << 19, 11));
    run_ok(cowdelta_bin().args([
        "create", "--mode", "content", "--compress", "zstd",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply", diff.to_str().unwrap(), applied.to_str().unwrap(),
    ]));
    assert_eq!(read_file(&applied), pattern(1 << 19, 11));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dry_run_writes_nothing() {
    let dir = tmpdir("dryrun");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    write_file(&target, &pattern(4096, 1));

    run_ok(cowdelta_bin().args([
        "create", "--dry-run", "--mode", "content", "--no-hash",
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    assert!(!diff.exists());
    fs::remove_dir_all(&dir).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn fiemap_mode_punched_hole_roundtrip() {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::fs::FileExt;

    let dir = tmpdir("fiemap");
    let base = dir.join("base.bin");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    let applied = dir.join("a.bin");

    let base_data = pattern(1 << 20, 4);
    write_file(&base, &base_data);

    // Reflink base -> target, then punch a hole and overwrite another region
    let src = File::open(&base).unwrap();
    let dst = File::create(&target).unwrap();
    let rc = unsafe { libc_ioctl_clone(dst.as_raw_fd(), src.as_raw_fd()) };
    if rc != 0 {
        // FICLONE unsupported; copy instead (fiemap mode will still work, just no SHARED extents)
        drop(dst);
        fs::copy(&base, &target).unwrap();
    } else {
        drop(dst);
    }

    // Punch hole at [65536, 131072) via fallocate
    let f = File::options().write(true).open(&target).unwrap();
    let rc = unsafe {
        nix::libc::fallocate(
            f.as_raw_fd(),
            nix::libc::FALLOC_FL_PUNCH_HOLE | nix::libc::FALLOC_FL_KEEP_SIZE,
            65536,
            65536,
        )
    };
    if rc == 0 {
        // Overwrite a small region
        let mut data = vec![0u8; 4096];
        data.copy_from_slice(&pattern(4096, 42));
        f.write_all_at(&data, 200 * 1024).unwrap();
        f.sync_all().unwrap();
    }
    drop(f);

    run_ok(cowdelta_bin().args([
        "create", "--mode", "auto", "--base", base.to_str().unwrap(),
        diff.to_str().unwrap(), target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply", "--base", base.to_str().unwrap(),
        diff.to_str().unwrap(), applied.to_str().unwrap(),
    ]));

    assert_eq!(read_file(&applied), read_file(&target));
    fs::remove_dir_all(&dir).ok();
}

#[cfg(target_os = "linux")]
fn libc_ioctl_clone(dst: i32, src: i32) -> i32 {
    const FICLONE: u64 = 0x4004_9409;
    unsafe { nix::libc::ioctl(dst, FICLONE as _, src) }
}

