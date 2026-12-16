# DawnBundle

DawnBundle is a Rust library and CLI for packaging resources and shipping small updates. A
`.dbundle` file contains a [binary DawnBundle header](FORMAT.md) followed by a
7z archive. The CLI generates both bundle types and includes a parser,
`DawnBundleParser`, for verification and resource lookup.

- A **base** stores the original resources.
- A **diff** stores new and changed files, plus the SHA-256 ID of its base.
  A client keeps the base and reads the diff first. If the diff omits a
  resource, the client can read it from the base.

## Build

```sh
cargo build --release --locked
./target/release/dawnbundle --help
```

The executable includes its own 7z writer and reader for the DawnBundle v1
layout. It runs without an external archiver. Run `cargo test --locked` for
the CLI tests. When `bsdtar` is installed, the tests also check the exported
archives with an independent 7z reader.

## Generate and read an update

In this example, `assets/` contains `title.txt` and `music/theme.ogg`.
The update changes only `title.txt`. Keep the generated bundles outside the
input folders so they stay out of later builds.

```sh
dawnbundle create base --dir=assets --output=base.dbundle
dawnbundle create diff --dir=update --base-path=base.dbundle --output=patch.dbundle
dawnbundle check --file-path=base.dbundle
dawnbundle inspect --file-path=patch.dbundle

# Comes from the diff
dawnbundle get base.dbundle patch.dbundle title.txt

# Falls back to the original resource
dawnbundle get base.dbundle patch.dbundle music/theme.ogg > theme.ogg

# Read the original version directly
dawnbundle get base.dbundle title.txt
```

Both `create` commands require an explicit `--dir` and `--output`. For a diff,
also provide `--base-path`. Use `--name=value` in any order and quote paths
containing spaces, for example `--dir="game assets"`.

Both commands print the new bundle ID and path. They append `.dbundle` if
needed. Output files must be new. The input scan includes regular files
recursively, including hidden and zero-byte files. It rejects symlinks and
special files. Empty directories, timestamps and permissions are omitted.

### Partial updates and complete snapshots

By default, `update/` can contain just the resources being updated. Matching
paths with identical bytes are skipped. Each changed file is stored in full.
A zero-byte file replaces the old contents with an empty file.

If the folder contains the **entire new version**, use `--full` to record
deletions for missing base paths.

```sh
dawnbundle create diff --dir=complete-assets --base-path=base.dbundle --output=patch-full.dbundle --full
```

A deletion hides that resource when reading through the diff. The base file
itself stays intact. Each diff refers directly to one base. When replacing a
previous diff, include every change you still want relative to that base.

## Read resources on demand

Opening a bundle verifies its SHA-256 ID once and indexes the compressed
offset of each file. Reuse the parser or the running CLI process to read
more resources. Each read seeks directly to the requested file and
decompresses just that stream. Nothing is extracted to disk.

For a diff, both interfaces look for a matching base in the same directory.
When no match is available, resources stored in the diff remain readable.
An explicitly supplied base must exist and match the recorded ID. Reopen
the parser or restart the CLI session to pick up a replacement bundle.

### Rust API

Add this checkout as a path dependency, adjusting the path for your project.

```toml
[dependencies]
dawnbundle = { path = "../DawnBundle" }
```

```rust
use dawnbundle::DawnBundleParser;
use std::io::{self, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bundle = DawnBundleParser::open("patch.dbundle")?;
    let title = bundle.read_file("title.txt")?;
    eprintln!("{}", String::from_utf8_lossy(&title));

    let mut music = bundle.open_file("music/theme.ogg")?;
    let mut output = io::stdout().lock();
    io::copy(&mut music, &mut output)?;
    output.flush()?;
    Ok(())
}
```

Use `DawnBundleParser::open_with_base("patch.dbundle", "archives/base.dbundle")`
to specify a base. `read_file` returns a verified `Vec<u8>`. `open_file`
returns a `ResourceReader` implementing `std::io::Read`. Its `len()` gives the
total decoded size. Each stream has its own position, so reads can be
interleaved. Reading the entire resource verifies its size, CRC-32 and
SHA-256. Dropping a stream early skips verification of its unread tail.

### Interactive CLI editor

Run `read` without a resource to browse and edit the selected bundle.

```sh
dawnbundle read --file-path=patch.dbundle
dawnbundle read --file-path=patch.dbundle --base-path=archives/base.dbundle
```

The list shows row numbers, uncompressed sizes, sources and paths. Type a
row number to preview its bytes. The preview shows offsets, hexadecimal
bytes and printable ASCII. It displays at most 16 rows of 16 bytes, with
`...` on the next line only when additional bytes exist.

| Command | Action |
| --- | --- |
| `list 2`, `next`, `prev` | Browse pages of 12 files |
| `view 3` or `view music/theme.ogg` | Preview a file |
| `add ui/icon.png ./icon.png` | Add a new resource from a local file |
| `replace 3 ./new.ogg` | Replace the contents of a resource |
| `rename 3 music/menu.ogg` | Change a resource path |
| `delete 3` | Remove a resource from the working list |
| `discard` | Undo all edits since the last save |
| `save` | Back up the current bundle and replace it |
| `?`, `quit` | Show help or exit |

Enter a command alone for prompts, including paths with spaces. Row
numbers follow the current sorted list and may change after edits.
Keep local source files available and unchanged until you save.

**Only `save` writes the bundle.** It checks the replacement, preserves
the previous bytes in `<bundle>.bak` and replaces the selected file.
Further backups use `.bak.1`, `.bak.2` and so on. Quitting or closing
stdin discards unsaved changes.

Editing a diff leaves its base untouched. Replacing an inherited file
creates a local override. Deleting it hides the base path. Renaming it
stores the data at its new path and hides the old one. If you edit a base,
older diffs still reference its previous ID. Use `--base-path=base.dbundle.bak`
to select the matching backup.

### Binary CLI reads

Use `--resource` to stream one file as raw bytes to stdout.

```sh
dawnbundle read --file-path=patch.dbundle --resource=music/theme.ogg > theme.ogg
```

For the persistent binary protocol, use `--stream` instead of opening the
editor. Send one UTF-8 resource path per line on stdin. Each response is
flushed before the next request. Close stdin to end the session. The 16-row
preview limit applies only in the editor. The Rust API, `--resource`,
`get` and `--stream` continue to return complete resources.

```sh
dawnbundle read --file-path=patch.dbundle --base-path=archives/base.dbundle --stream
```

- Success starts with `OK <size>\n` followed by exactly that many raw bytes.
  The size is decimal. There is no trailing separator. An empty file returns
  just `OK 0\n`.
- A lookup error returns `ERR <message>\n` and the session stays open.
- If a stream fails after its header has been sent, the process exits
  with a nonzero status. Discard the incomplete response.

### Check, inspect and export

`check` and `inspect` detect the bundle type from the header, validate the
7z layout and verify the bundle ID. `check` also decompresses each resource
in memory as a stream and verifies its size, CRC-32 and SHA-256. Either
command can read a standalone diff. A failed check exits with a nonzero
status and prints the error to stderr.

Both commands print the CLI version and detected type. `check` lists only
the contents of the file being checked. When inspecting a diff, `inspect`
also lists resources inherited from its base. For the example patch above,
`dawnbundle inspect --file-path=patch.dbundle` prints

```text
----
DawnBundle Version: 0.1.0 Bundle format: diff
----
Bundle content:
music/theme.ogg {{base}}
title.txt
```

The `{{base}}` suffix appears only in the listing. Use the original path
with `get`. New and overridden files appear once, without the suffix.
Deleted paths appear only as `delete "path"` after the file list.

`inspect` searches the diff's directory for a `.dbundle` whose verified ID
matches the required base. Use `--base-path` to override the search and
select a specific file. If the search finds no match or the specified path
is missing, `inspect` warns on stderr and lists just the diff. An explicitly
selected file that fails verification or has the wrong ID causes an error.

`inspect --verbose` appends the marks, IDs, payload offset and sizes of
files stored in the inspected bundle.
`get` checks that the diff references the supplied base ID and writes the
selected resource bytes to stdout.

```sh
dawnbundle inspect --file-path=patch.dbundle --base-path=archives/base.dbundle
dawnbundle inspect --file-path=base.dbundle --verbose
dawnbundle payload patch.dbundle patch.7z
```

Open the exported `.7z` with a 7z reader. A diff payload contains only the
changed and added files. Its base reference and deletion list live in the
DawnBundle header.

### Difference mode errors

The CLI checks the base before scanning the update folder. A missing base
or missing base mark produces the first error below. A missing ID mark,
truncated ID or failed integrity check produces the second.

```text
generate difference bundle failed: dawnbundle_base_file not found
generate difference bundle failed: dawnbundle_base_file_id not found or invalid
```

Both errors exit with a nonzero status and leave the base untouched.

## Name

“Dawn” is named after Dawn Hisomeru from vivid/stasis.
