use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};

use crate::format::{BASE, Entry, Header, Id, bundle_id, read_bytes};
use crate::reader::ResourceReader;
use crate::sevenzip;

mod editor;
pub use editor::BundleEditor;

const MISSING_BASE: &str = "generate difference bundle failed: dawnbundle_base_file not found";
const INVALID_ID: &str =
    "generate difference bundle failed: dawnbundle_base_file_id not found or invalid";

/// A verified bundle with an in-memory index and an optional verified base.
/// Open once and reuse it for multiple independent file reads.
pub struct DawnBundleParser {
    pub(crate) header: Header,
    pub(crate) id: Id,
    offset: u64,
    input: Arc<Mutex<File>>,
    base: Option<Box<Self>>,
}

impl DawnBundleParser {
    /// Open a base or diff, automatically finding a diff's base beside it.
    /// If no matching base exists, files stored in the diff remain readable.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut bundle = Self::open_single(path)?;
        if let Some(id) = bundle.header.parent {
            bundle.base = Self::find_base(path, id).map(Box::new);
        }
        Ok(bundle)
    }

    /// Open a diff and an explicit base, rejecting a missing or mismatched base.
    pub fn open_with_base(diff: impl AsRef<Path>, base: impl AsRef<Path>) -> Result<Self> {
        let mut bundle = Self::open_single(diff.as_ref())?;
        let id = bundle.header.parent.context("expected a diff bundle")?;
        let base = base.as_ref();
        let file = File::open(base).with_context(|| base.display().to_string())?;
        bundle.base = Some(Box::new(Self::open_matching(file, Some(id))?));
        Ok(bundle)
    }

    fn open_single(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| path.display().to_string())?;
        Self::open_matching(file, None)
    }

    fn open_matching(file: File, required_base: Option<Id>) -> Result<Self> {
        let mut input = BufReader::new(file);
        let mark = Header::read_mark(&mut input)?;
        Self::verify(input, &mark, required_base)
    }

    pub(crate) fn for_diff(path: &Path) -> Result<Self> {
        let file = match File::open(path) {
            Ok(file) if file.metadata()?.is_file() => file,
            Ok(_) => bail!(MISSING_BASE),
            Err(err) if err.kind() == io::ErrorKind::NotFound => bail!(MISSING_BASE),
            Err(err) => return Err(err.into()),
        };
        let mut input = BufReader::new(file);
        ensure!(
            Header::read_mark(&mut input).as_ref().ok() == Some(BASE),
            MISSING_BASE
        );
        Self::verify(input, BASE, None).map_err(|_| anyhow!(INVALID_ID))
    }

    fn verify(
        mut input: BufReader<File>,
        mark: &[u8; 21],
        required_base: Option<Id>,
    ) -> Result<Self> {
        let id = Header::read_id(&mut input, mark)?;
        // Skip unrelated candidates before reading their index or hashing the payload.
        if let Some(expected) = required_base {
            ensure!(
                mark == BASE && id == expected,
                "diff does not match this base ID"
            );
        }
        let (header, offset) = Header::read_index(&mut input, mark)?;
        let (signature, directory) = sevenzip::headers(&header.files)?;
        ensure!(
            read_bytes(&mut input)? == signature,
            "invalid 7z signature header"
        );
        let packed = u64::from_le_bytes(signature[12..20].try_into()?);
        let end = input
            .stream_position()?
            .checked_add(packed)
            .context("invalid packed length")?;
        ensure!(
            end.checked_add(directory.len() as u64) == Some(input.get_ref().metadata()?.len()),
            "invalid payload length"
        );
        input.seek(SeekFrom::Start(end))?;
        for chunk in directory.chunks(8192) {
            let mut buffer = [0; 8192];
            input.read_exact(&mut buffer[..chunk.len()])?;
            ensure!(&buffer[..chunk.len()] == chunk, "invalid 7z directory");
        }
        ensure!(bundle_id(&mut input)? == id, "SHA-256 bundle ID mismatch");
        Ok(Self {
            header,
            id,
            offset,
            input: Arc::new(Mutex::new(input.into_inner())),
            base: None,
        })
    }

    /// Verify every stored resource and print the bundle's contents.
    pub fn check(path: &Path) -> Result<()> {
        let bundle = Self::open_single(path)?;
        for name in bundle.header.files.keys() {
            io::copy(&mut bundle.open_file(name)?, &mut io::sink())
                .with_context(|| format!("checking {name:?}"))?;
        }
        bundle.print_listing(std::iter::empty(), false)
    }

    /// Print a resource listing, marking inherited paths with `{{base}}`.
    pub fn inspect(path: &Path, base_path: Option<&Path>, verbose: bool) -> Result<()> {
        let bundle = Self::open_single(path)?;
        let base = match (bundle.header.parent, base_path) {
            (None, None) => None,
            (None, Some(_)) => bail!("--base-path is only valid when inspecting a diff"),
            (Some(id), Some(path)) => match File::open(path) {
                Ok(file) => Some(Self::open_matching(file, Some(id))?),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    eprintln!(
                        "warning: base {} not found, listing only the diff.",
                        path.display()
                    );
                    None
                }
                Err(err) => return Err(err).with_context(|| path.display().to_string()),
            },
            (Some(id), None) => {
                let base = Self::find_base(path, id);
                if base.is_none() {
                    eprintln!(
                        "warning: matching base {} unavailable, listing only the diff. Use --base-path=<file> to include inherited resources.",
                        hex::encode(id)
                    );
                }
                base
            }
        };
        let inherited = base.iter().flat_map(|b| b.header.files.keys());
        bundle.print_listing(inherited, verbose)
    }

    fn find_base(diff: &Path, id: Id) -> Option<Self> {
        let dir = diff
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            if !path.extension()?.eq_ignore_ascii_case("dbundle")
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            Self::open_matching(File::open(path).ok()?, Some(id)).ok()
        })
    }

    fn print_listing<'a>(
        &'a self,
        base_paths: impl Iterator<Item = &'a String>,
        verbose: bool,
    ) -> Result<()> {
        let kind = if self.header.parent.is_some() {
            "diff"
        } else {
            "base"
        };
        let mut out = io::stdout().lock();
        writeln!(out, "----")?;
        writeln!(
            out,
            "DawnBundle Version: {} Bundle format: {kind}",
            env!("CARGO_PKG_VERSION")
        )?;
        writeln!(out, "----")?;
        writeln!(out, "Bundle content:")?;
        // Match lookup precedence without changing the stored resource names.
        let inherited = base_paths.filter(|name| {
            !self.header.files.contains_key(*name) && !self.header.removed.contains(*name)
        });
        let mut paths: Vec<_> = self.header.files.keys().map(|name| (name, "")).collect();
        paths.extend(inherited.map(|name| (name, " {{base}}")));
        paths.sort_unstable();
        for (name, suffix) in paths {
            if name.chars().any(char::is_control) {
                writeln!(out, "{name:?}{suffix}")?;
            } else {
                writeln!(out, "{name}{suffix}")?;
            }
        }
        for name in &self.header.removed {
            writeln!(out, "delete {name:?}")?;
        }
        if !verbose {
            return Ok(());
        }

        let (mark, id_mark) = self.header.marks();
        writeln!(out, "----")?;
        writeln!(out, "{}", str::from_utf8(&mark[..mark.len() - 1])?)?;
        writeln!(
            out,
            "{} {}",
            str::from_utf8(&id_mark[..id_mark.len() - 1])?,
            hex::encode(self.id)
        )?;
        if let Some(parent) = self.header.parent {
            writeln!(out, "dawnbundle_base_file_id {}", hex::encode(parent))?;
        }
        writeln!(out, "payload_offset {}", self.offset)?;
        for (name, file) in &self.header.files {
            writeln!(out, "file {} {name:?}", file.size)?;
        }
        Ok(())
    }

    /// Export the verified bundle's 7z payload to a new file.
    pub fn payload(path: &Path, output: &Path) -> Result<()> {
        let bundle = Self::open_single(path)?;
        let mut input = bundle
            .input
            .lock()
            .map_err(|_| anyhow!("bundle file lock poisoned"))?;
        input.seek(SeekFrom::Start(bundle.offset))?;
        create_output(output, |file| {
            io::copy(&mut *input, file)?;
            Ok(())
        })
    }

    /// Open a resource without decoding the rest of the bundle.
    /// A diff overrides its base and a deletion suppresses fallback.
    pub fn open_file(&self, name: impl AsRef<Path>) -> Result<ResourceReader> {
        let name = name
            .as_ref()
            .to_str()
            .context("resource paths must be UTF-8")?;
        #[cfg(windows)]
        let normalized = name.replace('\\', "/");
        #[cfg(windows)]
        let name = normalized.as_str();
        ensure!(
            !self.header.removed.contains(name),
            "resource deleted: {name}"
        );
        let (bundle, file) = if let Some(file) = self.header.files.get(name) {
            (self, file)
        } else if let Some(base) = self.base.as_deref() {
            let file = base
                .header
                .files
                .get(name)
                .with_context(|| format!("resource not found: {name}"))?;
            (base, file)
        } else if self.header.parent.is_some() {
            bail!("resource not found in diff and matching base unavailable: {name}");
        } else {
            bail!("resource not found: {name}");
        };

        ResourceReader::new(
            &bundle.input,
            bundle.offset + sevenzip::SIGNATURE_SIZE,
            file,
        )
        .with_context(|| format!("opening resource {name:?}"))
    }

    /// Read and verify a whole resource in memory. Use [Self::open_file]
    /// instead for large resources or incremental decoding.
    pub fn read_file(&self, name: impl AsRef<Path>) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_file(name)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

// Hash while comparing or packing resources without buffering the whole file.
pub fn transfer(mut input: impl Read, mut output: impl Write) -> Result<Entry> {
    let mut sha = Sha256::new();
    let mut crc = crc32fast::Hasher::new();
    let mut size = 0;
    let mut buffer = [0; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
        crc.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
        size += n as u64;
    }
    Ok(Entry {
        size,
        packed: 0,
        packed_offset: 0,
        crc: crc.finalize(),
        sha256: sha.finalize().into(),
    })
}

pub fn create_output<T>(path: &Path, write: impl FnOnce(&mut File) -> Result<T>) -> Result<T> {
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    let result = write(&mut file).and_then(|value| {
        file.sync_all()?;
        Ok(value)
    });
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    result
}
