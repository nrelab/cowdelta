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
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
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
        "create",
        "--mode",
        "content",
        "--base",
        base.to_str().unwrap(),
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply",
        "--base",
        base.to_str().unwrap(),
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "verify",
        "--base",
        base.to_str().unwrap(),
        "--target",
        applied.to_str().unwrap(),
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
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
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
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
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
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));

    let out = cowdelta_bin()
        .args([
            "apply",
            "--no-verify",
            diff.to_str().unwrap(),
            applied.to_str().unwrap(),
        ])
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
        "create",
        "--mode",
        "content",
        "--base",
        base.to_str().unwrap(),
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));

    let out = cowdelta_bin()
        .args([
            "apply",
            "--base",
            wrong_base.to_str().unwrap(),
            diff.to_str().unwrap(),
            applied.to_str().unwrap(),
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
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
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
        "create",
        "--mode",
        "content",
        "--compress",
        "zstd",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args(["apply", diff.to_str().unwrap(), applied.to_str().unwrap()]));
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
        "create",
        "--dry-run",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    assert!(!diff.exists());
    fs::remove_dir_all(&dir).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn fiemap_mode_punched_hole_roundtrip() {
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;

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
    let rc = libc_ioctl_clone(dst.as_raw_fd(), src.as_raw_fd());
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
        "create",
        "--mode",
        "auto",
        "--base",
        base.to_str().unwrap(),
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));
    run_ok(cowdelta_bin().args([
        "apply",
        "--base",
        base.to_str().unwrap(),
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));

    assert_eq!(read_file(&applied), read_file(&target));
    fs::remove_dir_all(&dir).ok();
}

#[cfg(target_os = "linux")]
fn libc_ioctl_clone(dst: i32, src: i32) -> i32 {
    const FICLONE: u64 = 0x4004_9409;
    unsafe { nix::libc::ioctl(dst, FICLONE as _, src) }
}

#[derive(serde::Serialize)]
#[allow(dead_code)]
enum TestRangeKind {
    Data,
    Hole,
}

#[derive(serde::Serialize)]
struct TestOp {
    kind: TestRangeKind,
    logical_offset: u64,
    length: u64,
}

#[derive(serde::Serialize)]
#[allow(dead_code)]
enum TestCompression {
    None,
    Zstd,
}

#[derive(serde::Serialize)]
struct TestHeader {
    magic: [u8; 8],
    version: u16,
    compression: TestCompression,
    block_size: u32,
    target_size: u64,
    base_size: Option<u64>,
    base_hash: Option<[u8; 32]>,
    target_hash: Option<[u8; 32]>,
    payload_hash: Option<[u8; 32]>,
    ops: Vec<TestOp>,
}

fn fake_v2_delta(path: &Path, target_size: u64, ops: Vec<TestOp>, payload: &[u8]) {
    let header = TestHeader {
        magic: *b"COWDv2\0\0",
        version: 2,
        compression: TestCompression::None,
        block_size: 4096,
        target_size,
        base_size: None,
        base_hash: None,
        target_hash: None,
        payload_hash: None,
        ops,
    };
    let mut bytes = bincode::serialize(&header).unwrap();
    let pad = (4096 - bytes.len() % 4096) % 4096;
    bytes.resize(bytes.len() + pad, 0);
    bytes.extend_from_slice(payload);
    write_file(path, &bytes);
}

fn data_op(offset: u64, length: u64) -> TestOp {
    TestOp {
        kind: TestRangeKind::Data,
        logical_offset: offset,
        length,
    }
}

fn run_expect_fail(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(
        !out.status.success(),
        "command unexpectedly succeeded: {:?}\nstdout: {}",
        cmd,
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn apply_rejects_op_beyond_target_size() {
    let dir = tmpdir("badop-range");
    let diff = dir.join("bad.cowdelta");
    let applied = dir.join("a.bin");

    fake_v2_delta(&diff, 4096, vec![data_op(0, 8192)], &[]);

    let err = run_expect_fail(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert!(err.contains("invalid cowdelta format"), "stderr: {err}");
    assert!(!applied.exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_rejects_overflowing_op_range() {
    let dir = tmpdir("badop-overflow");
    let diff = dir.join("bad.cowdelta");
    let applied = dir.join("a.bin");

    fake_v2_delta(&diff, u64::MAX, vec![data_op(u64::MAX - 4, 100)], &[]);

    let err = run_expect_fail(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert!(err.contains("invalid cowdelta format"), "stderr: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_rejects_overlapping_ops() {
    let dir = tmpdir("badop-overlap");
    let diff = dir.join("bad.cowdelta");
    let applied = dir.join("a.bin");

    fake_v2_delta(
        &diff,
        4096,
        vec![data_op(0, 100), data_op(50, 100)],
        &[0u8; 200],
    );

    let err = run_expect_fail(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert!(err.contains("overlap"), "stderr: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_rejects_zero_length_op() {
    let dir = tmpdir("badop-zero");
    let diff = dir.join("bad.cowdelta");
    let applied = dir.join("a.bin");

    fake_v2_delta(&diff, 4096, vec![data_op(0, 0)], &[]);

    let err = run_expect_fail(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert!(err.contains("invalid cowdelta format"), "stderr: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_rejects_absurd_ops_count_without_hanging() {
    let dir = tmpdir("badop-count");
    let diff = dir.join("bad.cowdelta");
    let applied = dir.join("a.bin");

    fake_v2_delta(&diff, 4096, vec![data_op(0, 16)], &[0u8; 16]);

    // Patch the ops Vec length prefix (u64 LE) to u64::MAX. With one op the
    // length field sits 8 + 20 bytes before the end of the serialized header,
    // which is inside the 4096-byte padded region; locate it via the op bytes.
    let mut bytes = fs::read(&diff).unwrap();
    // Serialized op = kind u32 (0) + offset u64 + length u64 = 20 bytes.
    // Find the trailing op pattern: 00 00 00 00 | 00*8 | 10 00 00 00 00 00 00 00
    let needle_tail: [u8; 8] = 16u64.to_le_bytes();
    let pos = bytes
        .windows(20)
        .rposition(|w| w[..8] == [0, 0, 0, 0, 0, 0, 0, 0] && w[12..20] == needle_tail)
        .expect("op pattern not found");
    // ops length field is 8 bytes before the first op element
    let len_pos = pos - 8;
    bytes[len_pos..len_pos + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    write_file(&diff, &bytes);

    let err = run_expect_fail(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert!(!err.is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn verify_reports_no_checksum_when_hashes_absent() {
    let dir = tmpdir("verify-nohash");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");

    write_file(&target, &pattern(8192, 21));
    run_ok(cowdelta_bin().args([
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));

    let out = cowdelta_bin()
        .args(["verify", diff.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("no checksum hashes stored"),
        "stdout: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn verify_rejects_trailing_payload_bytes() {
    let dir = tmpdir("verify-trailing");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");

    write_file(&target, &pattern(8192, 33));
    run_ok(cowdelta_bin().args([
        "create",
        "--mode",
        "content",
        "--no-hash",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));

    let mut bytes = fs::read(&diff).unwrap();
    bytes.push(0xAB);
    write_file(&diff, &bytes);

    let err = run_expect_fail(cowdelta_bin().args(["verify", diff.to_str().unwrap()]));
    assert!(err.contains("trailing data"), "stderr: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn create_rejects_out_of_range_block_size() {
    let dir = tmpdir("blocksize");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");
    write_file(&target, &pattern(4096, 1));

    for bad in ["0", "100", "67108865", "4294967295"] {
        let err = run_expect_fail(cowdelta_bin().args([
            "create",
            "--mode",
            "content",
            "--no-hash",
            "--block-size",
            bad,
            diff.to_str().unwrap(),
            target.to_str().unwrap(),
        ]));
        assert!(!err.is_empty(), "block-size {bad} unexpectedly accepted");
    }
    fs::remove_dir_all(&dir).ok();
}

#[derive(serde::Serialize)]
struct TestLegacyRange {
    logical_offset: u64,
    length: u64,
}

#[derive(serde::Serialize)]
struct TestLegacyHeader {
    magic: [u8; 8],
    target_size: u64,
    base_size: u64,
    ranges: Vec<TestLegacyRange>,
}

#[test]
fn legacy_v1_delta_applies_and_verifies() {
    let dir = tmpdir("legacy-v1");
    let target = dir.join("t.bin");
    let diff = dir.join("legacy.cowdelta");
    let applied = dir.join("a.bin");

    let data = pattern(8192, 55);
    write_file(&target, &data);

    let header = TestLegacyHeader {
        magic: *b"BDIFFv1\0",
        target_size: 8192,
        base_size: 0,
        ranges: vec![
            TestLegacyRange {
                logical_offset: 0,
                length: 4096,
            },
            TestLegacyRange {
                logical_offset: 4096,
                length: 4096,
            },
        ],
    };
    let mut bytes = bincode::serialize(&header).unwrap();
    let pad = (4096 - bytes.len() % 4096) % 4096;
    bytes.resize(bytes.len() + pad, 0);
    bytes.extend_from_slice(&data);
    write_file(&diff, &bytes);

    run_ok(cowdelta_bin().args([
        "apply",
        "--no-verify",
        diff.to_str().unwrap(),
        applied.to_str().unwrap(),
    ]));
    assert_eq!(read_file(&applied), data);

    let out = cowdelta_bin()
        .args(["verify", diff.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("v1"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn mutated_deltas_never_panic_verify() {
    let dir = tmpdir("mutate");
    let target = dir.join("t.bin");
    let diff = dir.join("d.cowdelta");

    write_file(&target, &pattern(1 << 16, 7));
    run_ok(cowdelta_bin().args([
        "create",
        "--mode",
        "content",
        diff.to_str().unwrap(),
        target.to_str().unwrap(),
    ]));

    let original = fs::read(&diff).unwrap();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for i in 0..300 {
        let mut bytes = original.clone();
        match next() % 4 {
            0 => {
                let pos = (next() as usize) % bytes.len().min(4096);
                bytes[pos] ^= (next() as u8) | 1;
            }
            1 => {
                let len = 1 + (next() as usize) % bytes.len();
                bytes.truncate(len);
            }
            2 => {
                let pos = 4096 + (next() as usize) % (bytes.len() - 4096);
                bytes[pos] ^= (next() as u8) | 1;
            }
            _ => {
                let extra = (next() as usize % 64) + 1;
                bytes.extend_from_slice(&[0xAB; 64][..extra]);
            }
        }
        write_file(&diff, &bytes);

        let out = cowdelta_bin()
            .args(["verify", diff.to_str().unwrap()])
            .output()
            .unwrap();
        assert_ne!(
            out.status.code(),
            Some(101),
            "verify panicked on mutation {i}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(&dir).ok();
}
