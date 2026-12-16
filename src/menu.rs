//! Line-oriented resource browser for the CLI. Binary reads and the library
//! stay independent of the display limits and terminal formatting here.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use dawnbundle::BundleEditor;

const PAGE_ROWS: usize = 12;
const HEX_WIDTH: usize = 16;
const PREVIEW_LIMIT: usize = 16 * HEX_WIDTH;
const RULE: &str = "------------------------------------------------------------------------";
const HELP: &str = "\
  list [page]           Show resources. Use next / prev to change pages.
  view <row or path>    Preview 16 lines of hex. A row number alone also works.
  add <path> <file>     Import a local file at a new resource path.
  replace <row> <file>  Replace a resource with a local file.
  rename <row> <path>   Move a resource to a new path in the bundle.
  delete <row or path>  Remove a resource from the current bundle.
  save                  Back up the original, then replace the current bundle.
  discard               Reset all pending edits.
  quit                  Close the editor.

For paths with spaces, enter a command alone and follow the prompts.
Use # followed by a row number to select a file by its position.";

fn preview(out: &mut impl Write, name: &str, reader: impl Read) -> Result<()> {
    // Read one byte beyond the display limit to distinguish 256 from 257 bytes.
    let mut buf = Vec::with_capacity(PREVIEW_LIMIT + 1);
    reader
        .take((PREVIEW_LIMIT + 1) as u64)
        .read_to_end(&mut buf)?;
    writeln!(out, "\nHEX   {}", name.escape_debug())?;
    if buf.is_empty() {
        writeln!(out, "(empty file)")?;
    }
    let visible = &buf[..buf.len().min(PREVIEW_LIMIT)];
    for (index, row) in visible.chunks(HEX_WIDTH).enumerate() {
        write!(out, "{:08X}  ", index * HEX_WIDTH)?;
        for i in 0..HEX_WIDTH {
            if i == HEX_WIDTH / 2 {
                write!(out, " ")?;
            }
            if let Some(b) = row.get(i) {
                write!(out, "{b:02X} ")?;
            } else {
                write!(out, "   ")?;
            }
        }
        write!(out, " |")?;
        for &b in row {
            let c = if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            };
            write!(out, "{c}")?;
        }
        writeln!(out, "|")?;
    }
    if buf.len() > PREVIEW_LIMIT {
        writeln!(out, "...")?;
    }
    Ok(())
}

fn page_count(editor: &BundleEditor) -> usize {
    editor.files().len().div_ceil(PAGE_ROWS).max(1)
}

fn page(
    out: &mut (impl Write + IsTerminal),
    path: &Path,
    editor: &BundleEditor,
    page: usize,
) -> Result<()> {
    let kind = if editor.is_diff() { "diff" } else { "base" };
    let status = if editor.is_dirty() {
        "UNSAVED"
    } else {
        "saved"
    };
    writeln!(
        out,
        "\nDawnBundle {}    {kind}    {}    [{status}]",
        env!("CARGO_PKG_VERSION"),
        path.display().to_string().escape_debug()
    )?;
    writeln!(out, "{RULE}")?;
    writeln!(out, "  {:>4} {:>12}   Source   Resource", "#", "Bytes")?;
    for (i, (name, size, source)) in editor
        .files()
        .enumerate()
        .skip((page - 1) * PAGE_ROWS)
        .take(PAGE_ROWS)
    {
        writeln!(
            out,
            "  {:>4} {size:>12}   {source:<8} {}",
            i + 1,
            name.escape_debug()
        )?;
    }
    if editor.files().len() == 0 {
        writeln!(out, "  (no resources)")?;
    }
    writeln!(out, "{RULE}")?;
    writeln!(
        out,
        "  {} files    Page {page}/{}    [l] List   [p] Prev   [n] Next",
        editor.files().len(),
        page_count(editor)
    )?;
    if editor.missing_base() {
        let warning = "Base unavailable. Only local diff resources are shown.";
        if out.is_terminal() {
            // Blink bright white text on red, resetting before the next line.
            writeln!(out, "  \x1b[5;97;41m{warning}\x1b[0m")?;
        } else {
            writeln!(out, "  {warning}")?;
        }
    }
    if editor.is_dirty() && !editor.is_diff() {
        writeln!(
            out,
            "  Existing diffs need the old base ID. Save keeps a backup."
        )?;
    }
    writeln!(
        out,
        "  [v] View HEX    [a] Add     [r] Replace    [m] Rename    [d] Delete"
    )?;
    writeln!(
        out,
        "  [s] Save        [q] Quit    [?] Help       [discard] Reset"
    )?;
    Ok(())
}

fn prompt(
    input: &mut impl BufRead,
    out: &mut impl Write,
    label: &str,
) -> io::Result<Option<String>> {
    write!(out, "{label}")?;
    out.flush()?;
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

fn field(
    input: &mut impl BufRead,
    out: &mut impl Write,
    value: &str,
    label: &str,
) -> Result<String> {
    if !value.is_empty() {
        return Ok(value.to_owned());
    }
    prompt(input, out, label)?
        .filter(|s| !s.is_empty())
        .context("cancelled")
}

fn resource(editor: &BundleEditor, key: &str) -> Result<String> {
    let number = key.strip_prefix('#').unwrap_or(key);
    if let Ok(index) = number.parse::<usize>() {
        let row = index.checked_sub(1).context("rows start at 1")?;
        return editor
            .files()
            .nth(row)
            .map(|(name, _, _)| name.to_owned())
            .context("row out of range");
    }
    Ok(key.to_owned())
}

fn split(input: &str) -> (&str, &str) {
    input
        .split_once(char::is_whitespace)
        .map(|(first, rest)| (first, rest.trim_start()))
        .unwrap_or((input, ""))
}

pub fn run(path: &Path, base: Option<&Path>) -> Result<()> {
    let mut editor = BundleEditor::open(path, base)?;
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut current = 1;
    page(&mut out, path, &editor, current)?;
    while let Some(line) = prompt(&mut input, &mut out, "\ndawnbundle> ")? {
        let (command, args) = split(line.trim());
        if command.is_empty() {
            continue;
        }
        if matches!(command, "quit" | "exit" | "q") {
            if editor.is_dirty() && interactive {
                let answer = prompt(
                    &mut input,
                    &mut out,
                    "Discard unsaved changes and quit? [y/N] ",
                )?;
                if !answer.is_some_and(|a| matches!(a.to_lowercase().as_str(), "y" | "yes")) {
                    continue;
                }
            }
            break;
        }
        let action = (|| -> Result<()> {
            match command {
                "help" | "?" => return Ok(writeln!(out, "{HELP}")?),
                "list" | "l" | "ls" => {
                    if !args.is_empty() {
                        let requested = args.parse().context("enter a page number")?;
                        ensure!(
                            (1..=page_count(&editor)).contains(&requested),
                            "page out of range"
                        );
                        current = requested;
                    }
                }
                "n" | "next" => current += 1,
                "p" | "prev" => current = current.saturating_sub(1),
                "a" | "add" | "r" | "replace" | "edit" | "modify" | "m" | "rename" => {
                    let existing = !matches!(command, "a" | "add");
                    let (key, local) = split(args);
                    let label = if existing {
                        "Row or resource path> "
                    } else {
                        "New resource path> "
                    };
                    let key = field(&mut input, &mut out, key, label)?;
                    let mut name = if existing {
                        resource(&editor, &key)?
                    } else {
                        key
                    };
                    if matches!(command, "m" | "rename") {
                        let new = field(&mut input, &mut out, local, "New resource path> ")?;
                        editor.rename(&name, &new)?;
                        name = new;
                    } else {
                        let source = field(&mut input, &mut out, local, "Local file> ")?;
                        editor.put(&name, Path::new(&source), existing)?;
                    }
                    let pos = editor
                        .files()
                        .position(|(n, _, _)| n == name)
                        .unwrap_or_default();
                    current = pos / PAGE_ROWS + 1;
                    writeln!(out, "Staged {name:?}. Type save to write changes.")?;
                }
                "d" | "delete" => {
                    let key = field(&mut input, &mut out, args, "Row or resource path> ")?;
                    let name = resource(&editor, &key)?;
                    editor.delete(&name)?;
                    writeln!(out, "Staged deletion of {name:?}.")?;
                }
                "save" | "s" => {
                    ensure!(args.is_empty(), "save takes no arguments");
                    let backup = editor.save()?;
                    writeln!(out, "Saved. Backup: {}", backup.display())?;
                }
                "discard" => editor.reset(),
                "v" | "view" | "hex" | "query" => {
                    let key = field(&mut input, &mut out, args, "Row or resource path> ")?;
                    let name = resource(&editor, &key)?;
                    return preview(&mut out, &name, editor.open_file(&name)?);
                }
                key if key.starts_with('#') || key.parse::<usize>().is_ok() => {
                    let name = resource(&editor, key)?;
                    return preview(&mut out, &name, editor.open_file(&name)?);
                }
                _ => bail!("unknown command, enter ? for help"),
            }
            current = current.clamp(1, page_count(&editor));
            page(&mut out, path, &editor, current)
        })();
        if let Err(error) = action {
            writeln!(out, "Error: {error:#}")?;
        }
    }
    if editor.is_dirty() {
        writeln!(out, "Unsaved changes discarded.")?;
    }
    Ok(())
}
