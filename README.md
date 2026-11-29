# cowdelta

Block-level file diff tool for copy-on-write (CoW) filesystems. Produces compact
`.cowdelta` files that capture only the regions of a target file that differ
from a base file, then reconstructs the target byte-for-byte on apply.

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

## Development

```sh
cargo test        # unit + integration tests
cargo build --release
```

The fiemap end-to-end path (`fiemap_mode_punched_hole_roundtrip`) only runs on
Linux.
