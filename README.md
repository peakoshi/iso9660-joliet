# iso9660-joliet

[![crates.io](https://img.shields.io/crates/v/iso9660-joliet.svg)](https://crates.io/crates/iso9660-joliet)
[![docs.rs](https://img.shields.io/docsrs/iso9660-joliet)](https://docs.rs/iso9660-joliet)
[![CI](https://github.com/peakoshi/iso9660-joliet/actions/workflows/ci.yml/badge.svg)](https://github.com/peakoshi/iso9660-joliet/actions/workflows/ci.yml)

Read files and directories from ISO 9660 and Joliet disc images with bounded memory and record limits. The core uses `no_std` with `alloc` and zero dependencies; the optional `std` feature adds `SeekReader` for `std::io::Read + Seek` sources.

## Try the inspect example

From the root of a clone, build a synthetic disc image in memory, list its Joliet directory tree, and stream a file with a Unicode name.

```sh
cargo run --example inspect_iso
```

## Usage

```rust
use iso9660_joliet::{Error, Iso9660};

fn read_header(image: &[u8]) -> Result<([u8; 16], usize), Error> {
    let mut iso = Iso9660::open(image)?;
    let entry = iso.lookup("docs/guide.txt")?;
    let mut bytes = [0; 16];
    let filled = iso.read_range_into(&entry, 0, &mut bytes)?;
    Ok((bytes, filled))
}
```

## Supported images

- Single-volume data images with 2048-byte logical blocks and a version 1
  primary volume descriptor. Recognized Joliet supplementary descriptors
  use `%/@`, `%/C` or `%/E`. The highest level wins by default, with the first
  descriptor breaking ties. `Selection` can force primary or require Joliet.
- Primary identifiers use printable ASCII. Joliet defaults to big-endian
  UCS-2. The opt-in UTF-16 mode accepts valid surrogate pairs. Both reject
  malformed identifier encodings. Joliet names may occupy the available
  identifier field of a directory record.
- Files can have multiple contiguous sections in any physical order.
  Sections must appear consecutively in the directory with the same raw
  identifier and matching flags. Reads use logical file order and stop at EOF.
- The reader uses directory records for traversal. It checks path table
  locations and sizes without parsing their contents. Boot and partition
  descriptors, other supplementary trees and directory system-use extensions
  are skipped. Interleaved sections, extended attributes and associated files
  return typed errors.

## Paths and limits

Names are case-sensitive by default. ASCII-insensitive lookup is optional.
On files, a terminal decimal version suffix in the range `1..=32767` and
its preceding dot, if present, are removed. Versionless primary file names
also have a terminal dot removed. A lookup with multiple matches
returns `Error::AmbiguousName`. Use `read_dir` to inspect matching entries
individually.

Slash is the path delimiter and a single leading slash is optional. Empty
components, traversal, controls, embedded separators, trailing dots or spaces,
and Windows device names are rejected in lookup paths. Directory listings and
walks omit entries whose names fail these checks while still validating their
records and extent chains. Entries are scoped to the reader that created them.

Lookup components are limited to 255 UTF-16 code units. A listed Joliet name
can exceed 255 bytes in UTF-8. Before extracting a file, check the destination
filesystem's filename limit separately.

Defaults cap descriptor scans at 64 sectors, directory depth at 32 below the
root, individual directories at 16 MiB, directory work per operation at
64 MiB and 65,536 records, and files at 1,024 extents. Directory links to active
ancestors are rejected. `read_file` allocates at most 16 MiB by default.
`read_range_into` writes to a caller-owned buffer and requests at most 16 KiB
per source read. `Options` can adjust the limits.

The format reference is ECMA-119, including Annex C for Joliet.
[ECMA-119](https://ecma-international.org/publications-and-standards/standards/ecma-119/)

Licensed under MIT or Apache-2.0, at your option.
