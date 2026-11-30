# cowdelta file format

cowdelta files (`.cowdelta`) are self-contained binary deltas. All integers
are little-endian fixed-width, encoded with `bincode` 1.x default options
(fixed-int encoding, enum discriminants as `u32`, `Option` as a `u8` tag,
`Vec` length as `u64`).

## COWDv2 (current)

Magic: `COWDv2\0\0` (8 bytes). Header layout, in field order:

| Field | Type | Notes |
|---|---|---|
| magic | `[u8; 8]` | `COWDv2\0\0` |
| version | `u16` | `2` |
| compression | enum `u32` | `0` = none, `1` = zstd |
| block_size | `u32` | content-diff block size, `512..=67108864` |
| target_size | `u64` | logical size of the reconstructed file |
| base_size | `Option<u64>` | size of required base file, if any |
| base_hash | `Option<[u8; 32]>` | BLAKE3 of base file |
| target_hash | `Option<[u8; 32]>` | BLAKE3 of reconstructed file |
| payload_hash | `Option<[u8; 32]>` | BLAKE3 of the *uncompressed* payload |
| ops | `Vec<DiffOp>` | see below |

`DiffOp` is 20 bytes: `kind` (enum `u32`: `0` = Data, `1` = Hole),
`logical_offset` (`u64`), `length` (`u64`).

The serialized header is zero-padded to a 4096-byte boundary; the payload
starts at that offset. For uncompressed payloads, Data op bytes are stored
concatenated in op order. For zstd, the concatenated stream is compressed as
a single frame. Hole ops carry no payload bytes.

### Reader invariants (enforced on read)

- magic and version must match exactly
- `ops.len() <= 10_000_000`
- header bytes consumed during deserialization are capped (~320 MiB)
- every op: `length > 0`, `logical_offset + length` must not overflow and
  must be `<= target_size`
- v2 ops must not overlap (adjacent ops are allowed); legacy v1 files are
  exempt from the overlap rule
- `verify` requires the payload to end exactly at the expected data length;
  trailing bytes are rejected

## Legacy BDIFFv1 (read-only)

Magic: `BDIFFv1\0` (8 bytes). Header: `target_size` (`u64`),
`base_size` (`u64`), `ranges: Vec<{logical_offset: u64, length: u64}>`.
Ranges map to Data ops; payload layout is identical (uncompressed, padded
to 4096). v1 files carry no hashes and no Hole ops.

## Trust model

Hashes are BLAKE3 integrity checks, not signatures — a malicious producer
can compute matching hashes. Only apply deltas from trusted sources.
