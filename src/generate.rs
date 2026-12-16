use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::DeflateEncoder};
use walkdir::WalkDir;

use crate::bundle::{DawnBundleParser, create_output, transfer};
use crate::format::{Entry, Header, ID_OFFSET, Id, bundle_id, check_name};
use crate::sevenzip;

fn index(folder: &Path, base: Option<&DawnBundleParser>, full: bool) -> Result<Header> {
    ensure!(
        folder.is_dir(),
        "input is not a folder: {}",
        folder.display()
    );
    let mut header = Header::default();
    if let Some(base) = base {
        header.parent = Some(base.id);
        if full {
            header.removed.extend(base.header.files.keys().cloned());
        }
    }
    for item in WalkDir::new(folder).follow_root_links(false) {
        let item = item?;
        if item.file_type().is_dir() {
            continue;
        }
        ensure!(
            item.file_type().is_file(),
            "not a regular file: {}",
            item.path().display()
        );
        let relative = item.path().strip_prefix(folder)?;
        let name = relative
            .to_str()
            .context("resource paths must be UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        check_name(&name)?;
        header.removed.remove(&name);
        if let Some(previous) = base.and_then(|b| b.header.files.get(&name))
            && item.metadata()?.len() == previous.size
            && transfer(File::open(item.path())?, io::sink())?.sha256 == previous.sha256
        {
            continue;
        }
        header.files.insert(name, Entry::default());
    }
    Ok(header)
}

pub(crate) fn pack(path: &Path, output: &mut File) -> Result<Entry> {
    let mut input = BufReader::new(File::open(path)?);
    if input.fill_buf()?.is_empty() {
        return transfer(input, io::sink());
    }
    let start = output.stream_position()?;
    let mut encoder = DeflateEncoder::new(output, Compression::default());
    let mut entry = transfer(input, &mut encoder)?;
    entry.packed = encoder.finish()?.stream_position()? - start;
    Ok(entry)
}

pub(crate) fn write_bundle(
    mut header: Header,
    output: &mut File,
    mut write_entry: impl FnMut(&str, &mut File) -> Result<Entry>,
) -> Result<Id> {
    // All numeric fields in the index have fixed width. Reserve the header
    // before streaming file contents, then fill in hashes and compressed sizes.
    let offset = header.encode()?.len() as u64;
    output.seek(SeekFrom::Start(offset + sevenzip::SIGNATURE_SIZE))?;
    for (name, entry) in &mut header.files {
        *entry = write_entry(name, output).with_context(|| format!("packing {name:?}"))?;
    }
    let (signature, directory) = sevenzip::headers(&header.files)?;
    output.write_all(&directory)?;
    output.rewind()?;
    output.write_all(&header.encode()?)?;
    output.write_all(&signature)?;

    let id = bundle_id(output)?;
    output.seek(SeekFrom::Start(ID_OFFSET as u64))?;
    output.write_all(&id)?;
    Ok(id)
}

/// Create a bundle and print its ID and output path. Supply a base path to
/// create a diff. A full snapshot records missing base paths as deletions.
pub fn generate(folder: &Path, output: &Path, base_path: Option<&Path>, full: bool) -> Result<()> {
    let base = base_path.map(DawnBundleParser::for_diff).transpose()?;
    let output = if output.extension().is_some_and(|ext| ext == "dbundle") {
        output.to_owned()
    } else {
        let mut name = output.as_os_str().to_owned();
        name.push(".dbundle");
        PathBuf::from(name)
    };
    let header = index(folder, base.as_ref(), full)?;
    let id = create_output(&output, |file| {
        write_bundle(header, file, |name, out| pack(&folder.join(name), out))
    })?;
    println!("{}  {}", hex::encode(id), output.display());
    Ok(())
}
