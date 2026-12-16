# DawnBundle binary format v1

A `.dbundle` consists of a variable-length header and a single 7z payload.
Offsets are byte offsets from the start of the bundle. Integers are unsigned
and little-endian. Each mark is ASCII followed by one zero byte. IDs and
file hashes are 32 raw SHA-256 bytes. The CLI displays them in hexadecimal.

## Header

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 10 | ASCII `DawnBundle` without a terminator |
| 10 | 2 | Version, currently `1` |
| 12 | 21 | `dawnbundle_base_file` or `dawnbundle_diff_file` |
| 33 | 24 | Matching `dawnbundle_base_file_id` or `dawnbundle_diff_file_id` |
| 57 | 32 | This bundle’s ID |
| 89 | 8 | Payload offset, equal to the total header length |
| 97 | 24 | Diff only, `dawnbundle_base_file_id` |
| 121 | 32 | Diff only, required base ID |

The index starts at offset 97 for a base and 153 for a diff. It contains
two `u32` counts, the number of files and the number of deletions, followed
by that many file records and then that many deletion records. A base has
zero deletions. The index ends exactly at the payload offset.

Each file record has the following fields in order.

| Field | Encoding |
| --- | --- |
| Path | `u16` UTF-8 byte length followed by the path bytes |
| Original size | `u64` bytes |
| Packed size | `u64` bytes in the 7z data region |
| CRC-32 | `u32` of the original bytes, as used by 7z |
| SHA-256 | 32 bytes over the original file contents |

A deletion record contains just a path encoded like the path in a file record.
Both lists are independently sorted in ascending UTF-8 byte order. Paths are
case-sensitive, unique across the two lists and relative to the input folder.
The separator is `/`. Empty components, `.`, `..`, NUL, backslash and colon
are invalid. There is no Unicode normalization.

## Bundle ID and verification

Compute SHA-256 over the entire bundle, replacing only the 32 bytes at
offsets 57 through 88 with zeros during hashing. Store the result at offset
57. The base ID in a diff participates in the hash, as do the index and
every byte of the 7z payload.

A reader checks the signature, version, marks, index, 7z layout and bundle
ID. For a diff, compare the required base ID with the verified ID of the
supplied base before looking up any resources. A digest detects accidental
changes. Authenticating the publisher requires a separate trust mechanism.

## 7z payload

The payload uses the [7z container format](https://github.com/ip7z/7zip/blob/main/DOC/7zFormat.txt)
with one independent [Deflate stream](https://github.com/ip7z/7zip/blob/main/DOC/Methods.txt)
per nonempty file. Version 1 uses a canonical subset that lets the parser
check the 7z metadata against the index. The reference encoder is
[`src/sevenzip.rs`](src/sevenzip.rs).

- A 32-byte 7z signature header uses version 0.4.
- Raw Deflate streams follow in index order, with no padding. The stream
  for a file starts at the payload offset plus 32 plus the sum of all
  preceding packed sizes.
- The uncompressed 7z next header contains the packed sizes, one folder
  per stream with method ID `04 01 08`, unpacked sizes and CRCs, default
  substream information, and inline UTF-16LE paths. Empty files have zero
  packed size and use the EmptyStream and EmptyFile bitmaps.
- With no files, the 7z payload consists of the signature header alone.
  Its next-header offset, length and CRC are all zero.

## Lookup

1. If the diff lists the path as deleted, report it missing.
2. If the diff contains the path, read that file from the diff.
3. Otherwise read the file from the base, or report it missing if absent.
4. Check the decoded size, CRC-32 and SHA-256 against the selected record.

Partial and full updates use the same wire format. Only explicitly listed
deletions suppress fallback. Diffs cannot use another diff as their base.
