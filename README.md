# cowdelta

[![CI](https://github.com/mdabdullah0636/cowdelta/actions/workflows/ci.yml/badge.svg)](https://github.com/mdabdullah0636/cowdelta/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-edition%202021-orange.svg)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/platform-linux%20%7C%20macos-lightgrey.svg)](#requirements)

Block-level file diff tool for copy-on-write (CoW) filesystems. Produces compact
`.cowdelta` files that capture only the regions of a target file that differ
from a base file, then reconstructs the target byte-for-byte on apply.

## How it works

```mermaid
flowchart LR
    subgraph create["cowdelta create"]
        T[target.bin] -->|fiemap extents or<br/>content block compare| ENG{diff engine}
        B[base.bin] --> ENG
        ENG -->|Data + Hole ops| D[delta.cowdelta]
    end

    subgraph apply["cowdelta apply"]
        D -->|clone base<br/>FICLONE or sparse copy| R[reconstructed.bin]
        R -->|write Data ops<br/>punch Hole ops| OUT[target.bin ✓]
    end

    create ==> apply
```

A `.cowdelta` file stores only what changed. Unchanged regions are never
copied — on apply they come from the base file (reflinked when possible).

```
target.bin   ████████████████████████████████  1.0 MiB
base.bin     ████████████████████████████████  1.0 MiB   (reflinked copy)

changed:     ░░░░░░░░████░░░░░░░░░░░░░░░░░░░      8 KiB Data op
punch hole:  ░░░░████████████░░░░░░░░░░░░░░░     64 KiB Hole op

=> delta.cowdelta ≈ 72 KiB payload + small header   (~7% of target)
```

## Features

- **Hybrid diff engine** — `--mode auto` uses fast `fiemap` extent comparison on
  same-device reflinked files (btrfs/xfs) and automatically falls back to a
  streaming content diff everywhere else. `--mode fiemap` and `--mode content`
  force a strategy.
- **Sparse-aware** — holes in the target are stored as `Hole` ops and restored
  with `fallocate(FALLOC_FL_PUNCH_HOLE)` (zero-fill fallback), so sparse files
  stay sparse.
- **COWDv2 format** — magic-detected, explicit `Data`/`Hole` range kinds,
  optional zstd payload compression, and BLAKE3 checksums for base, target, and
  payload. Legacy `BDIFFv1` files remain readable.
- **Atomic apply** — output is written to a temp file in the destination
  directory and `persist`ed only after fsync and optional hash verification.
- **Integrity tooling** — `verify` checks payload/base/target hashes;
  `view` inspects headers, ops (with `--offset`/`--window` filtering and
  `--json`), or raw filesystem extents.

## Usage

```sh
# Create a diff (base is optional)
cowdelta create [--base base.bin] [--mode auto|fiemap|content] \
    [--compress none|zstd] [--block-size 4096] [--no-hash] [--dry-run] [-f] \
    out.cowdelta target.bin

# Reconstruct the target (atomically)
cowdelta apply [--base base.bin] [--no-verify] [--dry-run] [-f] \
    in.cowdelta target.bin

# Verify diff integrity and optional base/target hashes
cowdelta verify [--base base.bin] [--target target.bin] in.cowdelta

# Inspect a cowdelta file or raw extents of a regular file
cowdelta view [--offset 0x... --window 1048576] [--json] input
```

Typical reflink workflow on btrfs/xfs:

```sh
cp --reflink=always base.bin target.bin   # or FICLONE
# ... modify target.bin ...
cowdelta create --base base.bin delta.cowdelta target.bin
cowdelta apply --base base.bin delta.cowdelta restored.bin
cmp target.bin restored.bin               # identical
```

## Requirements

- Linux for full functionality: `fiemap`, `copy_file_range`, `fallocate`, and
  `FICLONE` are Linux-specific. `--mode content` works on other Unix platforms
  (macOS tested); fiemap-dependent paths degrade or fall back automatically.
- Reflink-capable filesystem (btrfs, xfs) for the fast fiemap strategy and
  FICLONE cloning; everything else transparently uses content diffing and
  sparse copies.

## Limits and trust model

- `--block-size` must be in `512..=67108864`; deltas are rejected if they
  declare more than 10,000,000 operations or contain out-of-range, overlapping,
  or malformed ops.
- `verify` reports exactly which checks ran. Deltas created with `--no-hash`
  store no checksums, so `verify` can only confirm the payload decodes cleanly
  — it says so explicitly rather than claiming payload verification.
- BLAKE3 hashes detect corruption, not tampering: anyone can produce a delta
  with matching hashes. Treat hashes as integrity checks, not signatures.
- Keep source files stable while running `create`; the tool checks file
  metadata before and after and fails if a source changed mid-diff.
- Applying without `--force` never overwrites an existing destination,
  including one that appears between the initial check and the atomic rename.

See [docs/FORMAT.md](docs/FORMAT.md) for the binary format specification and
reader invariants.

## Development

```sh
cargo test        # unit + integration tests
cargo bench       # criterion benchmarks (diff strategies, header codec)
cargo build --release

# Coverage-guided fuzzing of the delta parser (requires cargo-fuzz + nightly)
cargo install cargo-fuzz
cargo +nightly fuzz run parse
```

The fiemap end-to-end path (`fiemap_mode_punched_hole_roundtrip`) only runs on
Linux.
