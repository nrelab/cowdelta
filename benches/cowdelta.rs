use cowdelta::diff::{compute_diff_ops, DiffStrategy};
use cowdelta::format::{CompressionKind, CowDeltaHeader, DiffOp};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::PathBuf;

const MIB: usize = 1024 * 1024;

fn write_pattern(path: &PathBuf, size: usize, mutate_every: usize) -> Vec<u8> {
    let mut data = vec![0u8; size];
    for (i, b) in data.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    for i in (0..size).step_by(mutate_every) {
        data[i] ^= 0xFF;
    }
    fs::write(path, &data).unwrap();
    data
}

fn bench_content_diff(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let base_path = dir.path().join("base.bin");
    let target_path = dir.path().join("target.bin");

    let base_size = 8 * MIB;
    let base_data = write_pattern(&base_path, base_size, usize::MAX);
    let mut target_data = base_data.clone();
    for i in (0..target_data.len()).step_by(64 * 1024) {
        target_data[i] ^= 0xFF;
    }
    fs::write(&target_path, &target_data).unwrap();

    let target = File::open(&target_path).unwrap();
    let base = File::open(&base_path).unwrap();
    let size = base_size as u64;

    let mut group = c.benchmark_group("content_diff");
    for strategy in [DiffStrategy::Content, DiffStrategy::Auto] {
        group.bench_with_input(
            BenchmarkId::new("with_base", format!("{strategy:?}")),
            &strategy,
            |b, strategy| {
                b.iter(|| {
                    compute_diff_ops(
                        &target,
                        &target_path,
                        size,
                        Some((&base, base_path.as_path(), size)),
                        *strategy,
                        4096,
                    )
                    .unwrap()
                })
            },
        );
        group.bench_with_input(
            BenchmarkId::new("no_base", format!("{strategy:?}")),
            &strategy,
            |b, strategy| {
                b.iter(|| {
                    compute_diff_ops(&target, &target_path, size, None, *strategy, 4096).unwrap()
                })
            },
        );
    }
    group.finish();
}

fn bench_sparse_diff(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let target_path = dir.path().join("sparse.bin");

    let mut f = File::create(&target_path).unwrap();
    f.write_all(&[0xAB; 4096]).unwrap();
    f.set_len(16 * MIB as u64).unwrap();
    drop(f);

    let target = File::open(&target_path).unwrap();
    let size = 16 * MIB as u64;

    c.bench_function("content_diff_sparse_16mib", |b| {
        b.iter(|| {
            compute_diff_ops(
                &target,
                &target_path,
                size,
                None,
                DiffStrategy::Content,
                4096,
            )
            .unwrap()
        })
    });
}

fn bench_header_roundtrip(c: &mut Criterion) {
    let ops: Vec<DiffOp> = (0..10_000)
        .map(|i| DiffOp::data(i as u64 * 4096, 4096))
        .collect();
    let header = CowDeltaHeader::new_v2(
        CompressionKind::None,
        4096,
        10_000 * 4096,
        None,
        None,
        None,
        Some([0xAB; 32]),
        ops,
    );

    let mut buf = Cursor::new(Vec::new());
    header.write_padded(&mut buf).unwrap();
    let bytes = buf.into_inner();

    let mut group = c.benchmark_group("header");
    group.bench_function("write_padded_10k_ops", |b| {
        b.iter(|| {
            let mut cursor = Cursor::new(Vec::new());
            header.write_padded(&mut cursor).unwrap();
        })
    });
    group.bench_function("read_from_10k_ops", |b| {
        b.iter(|| {
            let mut cursor = Cursor::new(bytes.clone());
            CowDeltaHeader::read_from(&mut cursor).unwrap()
        })
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_content_diff,
    bench_sparse_diff,
    bench_header_roundtrip
);
criterion_main!(benches);
