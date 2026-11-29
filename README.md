# cowdelta

[![CI](https://github.com/mdabdullah0636/cowdelta/actions/workflows/ci.yml/badge.svg)](https://github.com/mdabdullah0636/cowdelta/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust 2021 Edition](https://img.shields.io/badge/rust-2021%20edition-orange.svg)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/platform-linux%20%7C%20macos-lightgrey.svg)](#requirements)
[![Crates.io](https://img.shields.io/crates/v/cowdelta.svg)](https://crates.io/crates/cowdelta)
[![Documentation](https://docs.rs/cowdelta/badge.svg)](https://docs.rs/cowdelta)

**Compact, block-level diffs for large files and copy-on-write filesystems.**

Cowdelta captures only changed regions and holes, stores them in a portable
`.cowdelta` file, and reconstructs the target byte-for-byte during apply.

## How it works

```mermaid
flowchart LR
    subgraph create[Create]
        Target[Target file] --> Engine{Diff engine}
        Base[Base file] --> Engine
        Engine -->|fiemap or content comparison| Delta[delta.cowdelta]
    end

    subgraph apply[Apply]
        Delta2[delta.cowdelta] --> Clone[Clone or copy the base]
        Base2[Base file] --> Clone
        Clone --> Operations[Write data and punch holes]
        Operations --> Output[Reconstructed target]
    end

    create ==> apply
```

A `.cowdelta` file contains a header and a sequence of `Data` and `Hole`
operations:

```text
Target:  ████████████████████████████████  1 MiB

Base:    ████████████████████████████████  1 MiB
             └── reused unchanged regions

Data:    ░░░░░░░░████░░░░░░░░░░░░░░░░░░░      8 KiB
Hole:    ░░░░████████████░░░░░░░░░░░░░░░     64 KiB

Diff:    header + approximately 72 KiB payload  (~7% of target)
```

The size above is illustrative and depends on block size and file contents.

## Features

- **Hybrid diff engine** — `--mode auto` uses `fiemap` extents for compatible
  same-device files and falls back to streaming content comparison for other
  filesystems and storage layouts.
- **Forced modes** — `--mode fiemap` and `--mode content` select a diff strategy
  explicitly.
- **Sparse-file aware** — target holes are represented by `Hole` operations and
  restored with `fallocate(FALLOC_FL_PUNCH_HOLE)`, with a zero-fill fallback.
- **COWDv2 format** — supports explicit `Data` and `Hole` ranges, optional zstd
  compression, BLAKE3 checksums, and legacy `BDIFFv1` reading.
- **Atomic apply** — writes to a temporary file beside the destination, verifies
  the result when requested, and persists it only after a successful sync.
- **Integrity tooling** — `verify` checks payload, base, and target hashes;
  `view` inspects headers and operations, filters ranges, emits JSON, or shows
  raw filesystem extents.

## Requirements

- Linux provides the full feature set: `fiemap`, `copy_file_range`,
  `fallocate`, and `FICLONE`.
- Other Unix systems use content diffing and supported file operations where
  available. macOS is tested.
- Reflink-capable filesystems such as btrfs or XFS provide the fastest
  reflink workflow and `FICLONE` support.
- Other filesystems transparently use content diffing and sparse copies.

## Installation

### Cargo

```sh
cargo install cowdelta
```

### From source

```sh
git clone https://github.com/mdabdullah0636/cowdelta.git
cd cowdelta
cargo build --release
```

The executable is available at `target/release/cowdelta`.

## Usage

### Create a diff

```sh
cowdelta create [OPTIONS] <DELTA> <TARGET>
```

| Option | Description |
| --- | --- |
| `--base <FILE>` | Use a base file for cloning and changed-range detection |
| `--mode <MODE>` | Diff mode: `auto`, `fiemap`, or `content` |
| `--compress <TYPE>` | Payload compression: `none` or `zstd` |
| `--block-size <BYTES>` | Comparison block size; default is `4096` |
| `--no-hash` | Do not record file or payload hashes |
| `--dry-run` | Analyze and report without writing output |
| `-f, --force` | Replace an existing output file |

Example:

```sh
cowdelta create \
    --base base.bin \
    --mode auto \
    --compress zstd \
    out.cowdelta target.bin
```

Create a diff without a base:

```sh
cowdelta create target.cowdelta target.bin
```

### Apply a diff

```sh
cowdelta apply [OPTIONS] <DELTA> <TARGET>
```

| Option | Description |
| --- | --- |
| `--base <FILE>` | Base file used to clone unchanged regions |
| `--no-verify` | Skip verification of the reconstructed file |
| `--dry-run` | Validate and report without writing the result |
| `-f, --force` | Replace an existing output file |

Example:

```sh
cowdelta apply \
    --base base.bin \
    out.cowdelta restored.bin
```

When no base is supplied, apply must have sufficient data and metadata in the
diff to reconstruct the target.

### Verify integrity

```sh
cowdelta verify [--base base.bin] [--target target.bin] in.cowdelta
```

Verification can check the payload and, when a base or target is supplied, their
stored BLAKE3 hashes.

### Inspect a diff or filesystem extents

```sh
cowdelta view [OPTIONS] <INPUT>
```

| Option | Description |
| --- | --- |
| `--offset <ADDRESS>` | Start offset, in bytes or hexadecimal |
| `--window <BYTES>` | Maximum range to inspect |
| `--json` | Emit machine-readable JSON |
| `--raw-extents` | Inspect raw filesystem extents for a regular file |

Example:

```sh
cowdelta view --json --offset 0x1000 --window 1048576 in.cowdelta
```

## Typical reflink workflow

On a reflink-capable filesystem:

```sh
cp --reflink=always base.bin target.bin
# Modify target.bin.

cowdelta create --base base.bin delta.cowdelta target.bin
cowdelta apply --base base.bin delta.cowdelta restored.bin
cmp target.bin restored.bin
```

For a non-CoW or cross-platform filesystem:

```sh
cowdelta create --mode content --base base.bin delta.cowdelta target.bin
cowdelta apply --base base.bin delta.cowdelta restored.bin
cmp target.bin restored.bin
```

## Format

Cowdelta uses the **COWDv2** format:

- Explicit `Data` operations for changed file ranges
- `Hole` operations for sparse ranges
- Optional zstd payload compression
- BLAKE3 checksums for payload and optional base/target verification
- Magic-based format detection
- Read compatibility for legacy `BDIFFv1` files

## Development

```sh
cargo test
cargo build --release
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

The Linux-only fiemap end-to-end test is
`fiemap_mode_punched_hole_roundtrip`.

## License

Licensed under the [MIT License](LICENSE).
