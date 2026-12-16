//! Staged changes for the interactive editor. The open bundle stays immutable
//! until a replacement and a verified backup are ready in the same directory.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{DawnBundleParser, create_output, transfer};
use crate::format::{Entry, Header, check_name};
use crate::generate::{pack, write_bundle};
use crate::sevenzip;

enum Source {
    Stored,
    Inherited,
    Renamed { original: String, from_base: bool },
    Local(PathBuf),
}

struct Item {
    source: Source,
    entry: Entry,
}

/// A working list of resources. Only [Self::save] changes the bundle on disk.
pub struct BundleEditor {
    path: PathBuf,
    bundle: DawnBundleParser,
    items: BTreeMap<String, Item>,
    dirty: bool,
}

impl BundleEditor {
    /// Start a session for the selected bundle. If this is a diff, its base
    /// supplies inherited resources and is never a save target.
    pub fn open(path: &Path, base: Option<&Path>) -> Result<Self> {
        let bundle = match base {
            Some(base) => DawnBundleParser::open_with_base(path, base)?,
            None => DawnBundleParser::open(path)?,
        };
        let mut editor = Self {
            path: path.to_owned(),
            bundle,
            items: BTreeMap::new(),
            dirty: false,
        };
        editor.reset();
        Ok(editor)
    }

    pub fn is_diff(&self) -> bool {
        self.bundle.header.parent.is_some()
    }

    pub fn missing_base(&self) -> bool {
        self.is_diff() && self.bundle.base.is_none()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Discard staged edits, returning to the most recently saved contents.
    pub fn reset(&mut self) {
        self.items.clear();
        if let Some(base) = &self.bundle.base {
            for (name, &entry) in &base.header.files {
                if !self.bundle.header.removed.contains(name) {
                    self.items.insert(
                        name.clone(),
                        Item {
                            source: Source::Inherited,
                            entry,
                        },
                    );
                }
            }
        }
        for (name, &entry) in &self.bundle.header.files {
            self.items.insert(
                name.clone(),
                Item {
                    source: Source::Stored,
                    entry,
                },
            );
        }
        self.dirty = false;
    }

    /// Each row contains the current path, byte length and content source.
    pub fn files(&self) -> impl ExactSizeIterator<Item = (&str, u64, &'static str)> {
        self.items.iter().map(|(name, item)| {
            let source = match item.source {
                Source::Stored if self.is_diff() => "diff",
                Source::Stored | Source::Inherited => "base",
                Source::Local(_) | Source::Renamed { .. } => "staged",
            };
            (name.as_str(), item.entry.size, source)
        })
    }

    /// Open a staged or existing file. The caller decides how much to read.
    pub fn open_file(&self, name: &str) -> Result<Box<dyn Read>> {
        let item = self
            .items
            .get(name)
            .with_context(|| format!("resource not found: {name:?}"))?;
        match &item.source {
            Source::Local(path) => Ok(Box::new(File::open(path)?)),
            Source::Renamed { original, .. } => Ok(Box::new(self.bundle.open_file(original)?)),
            _ => Ok(Box::new(self.bundle.open_file(name)?)),
        }
    }

    /// Stage a local file and remember its digest to detect changes before saving.
    pub fn put(&mut self, name: &str, path: &Path, replace: bool) -> Result<()> {
        check_name(name)?;
        if replace {
            ensure!(
                self.items.contains_key(name),
                "resource not found: {name:?}"
            );
        } else {
            ensure!(
                !self.items.contains_key(name),
                "resource already exists: {name:?}"
            );
        }
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular file"
        );
        let entry = transfer(File::open(path)?, io::sink())?;
        self.items.insert(
            name.to_owned(),
            Item {
                source: Source::Local(path.to_owned()),
                entry,
            },
        );
        self.dirty = true;
        Ok(())
    }

    /// Move a resource, retaining its original stream until the next save.
    pub fn rename(&mut self, name: &str, new: &str) -> Result<()> {
        check_name(new)?;
        ensure!(
            !self.items.contains_key(new),
            "resource already exists: {new:?}"
        );
        let mut item = self
            .items
            .remove(name)
            .with_context(|| format!("resource not found: {name:?}"))?;
        if matches!(item.source, Source::Inherited | Source::Stored) {
            item.source = Source::Renamed {
                original: name.to_owned(),
                from_base: matches!(item.source, Source::Inherited),
            };
        }
        self.items.insert(new.to_owned(), item);
        self.dirty = true;
        Ok(())
    }

    /// Remove a resource from the working list, masking inherited files on save.
    pub fn delete(&mut self, name: &str) -> Result<()> {
        ensure!(
            self.items.remove(name).is_some(),
            "resource not found: {name:?}"
        );
        self.dirty = true;
        Ok(())
    }

    fn header(&self) -> Header {
        let original = &self.bundle.header;
        let mut header = Header {
            parent: original.parent,
            removed: original.removed.clone(),
            ..Header::default()
        };
        let base = self.bundle.base.as_deref().map(|b| &b.header);
        if self.is_diff() {
            // If the base is missing, conservatively mask deleted local paths
            // so they cannot reappear when the base becomes available again.
            for name in base.unwrap_or(original).files.keys() {
                if !self.items.contains_key(name) {
                    header.removed.insert(name.clone());
                }
            }
        }
        for (name, item) in &self.items {
            header.removed.remove(name);
            if matches!(item.source, Source::Inherited) {
                continue;
            }
            if let Some(previous) = base.and_then(|h| h.files.get(name))
                && previous.sha256 == item.entry.sha256
            {
                continue;
            }
            header.files.insert(name.clone(), item.entry);
        }
        header
    }

    fn write_item(&self, name: &str, output: &mut File) -> Result<Entry> {
        let item = &self.items[name];
        if let Source::Local(path) = &item.source {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected a regular file"
            );
            let entry = pack(path, output)?;
            ensure!(
                entry.sha256 == item.entry.sha256,
                "source changed after staging: {}",
                path.display()
            );
            return Ok(entry);
        }
        // Reuse the exact compressed bytes of unchanged files.
        let source = match item.source {
            Source::Renamed {
                from_base: true, ..
            } => self.bundle.base.as_deref().context("missing base")?,
            _ => &self.bundle,
        };
        let mut input = source
            .input
            .lock()
            .map_err(|_| io::Error::other("bundle file lock poisoned"))?;
        let start = source.offset + sevenzip::SIGNATURE_SIZE + item.entry.packed_offset;
        input.seek(SeekFrom::Start(start))?;
        let n = io::copy(&mut (&mut *input).take(item.entry.packed), output)?;
        ensure!(n == item.entry.packed, "truncated packed file");
        Ok(item.entry)
    }

    /// Replace the selected bundle and return the path of its original backup.
    pub fn save(&mut self) -> Result<PathBuf> {
        ensure!(self.dirty, "no pending changes");
        let metadata = self.path.symlink_metadata()?;
        ensure!(metadata.is_file(), "saving requires a regular bundle file");
        let temp = available_sibling(&self.path, ".tmp")?;
        let backup = available_sibling(&self.path, ".bak")?;
        create_output(&temp, |out| {
            out.set_permissions(metadata.permissions())?;
            write_bundle(self.header(), out, |name, output| {
                self.write_item(name, output)
            })
        })?;

        let commit = (|| -> Result<DawnBundleParser> {
            let replacement = DawnBundleParser::open_single(&temp)?;
            create_output(&backup, |out| {
                out.set_permissions(metadata.permissions())?;
                io::copy(&mut File::open(&self.path)?, out)?;
                out.rewind()?;
                let original = DawnBundleParser::open_matching(out.try_clone()?, None)?;
                ensure!(
                    original.id == self.bundle.id,
                    "bundle changed on disk, reopen it before saving"
                );
                Ok(())
            })?;
            fs::rename(&temp, &self.path)?;
            Ok(replacement)
        })();
        if commit.is_err() {
            let _ = fs::remove_file(&temp);
        }
        let mut replacement = commit?;
        replacement.base = self.bundle.base.take();
        self.bundle = replacement;
        self.reset();
        Ok(backup)
    }
}

fn available_sibling(path: &Path, suffix: &str) -> Result<PathBuf> {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    let mut candidate = PathBuf::from(&name);
    let mut i = 1;
    while candidate.try_exists()? {
        let mut next = name.clone();
        next.push(format!(".{i}"));
        candidate = next.into();
        i += 1;
    }
    Ok(candidate)
}
