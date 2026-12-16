use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};

use dawnbundle::{DawnBundleParser, generate};

mod menu;

const USAGE: &str = "\
DawnBundle — generate and inspect 7z-based resource bundles

Usage:
  dawnbundle create base --dir=<folder> --output=<output.dbundle>
  dawnbundle create diff --dir=<folder> --base-path=<base.dbundle> --output=<output.dbundle> [--full]
  dawnbundle check --file-path=<bundle.dbundle>
  dawnbundle inspect --file-path=<bundle.dbundle> [--base-path=<base.dbundle>] [--verbose]
  dawnbundle read --file-path=<bundle.dbundle> [--base-path=<base.dbundle>] [--resource=<path> | --stream]
  dawnbundle get <base.dbundle> [<diff.dbundle>] <resource-path>
  dawnbundle payload <bundle.dbundle> <output.7z>

Diffs keep omitted resources from the base. Use --full to record deletions.
Check verifies every stored resource. Inspect adds {{base}} to inherited paths.
Inspect finds the matching base beside the diff or uses --base-path. Use --verbose for metadata.
Read opens the editor. View previews 16 hex rows. Save creates a backup.
Use --resource or get for raw bytes, or --stream for repeated binary requests.";

struct Options<'a> {
    paths: BTreeMap<&'a str, &'a Path>,
    enabled: bool,
}

impl<'a> Options<'a> {
    fn required(&self, key: &str) -> Result<&'a Path> {
        self.paths
            .get(key)
            .copied()
            .with_context(|| format!("missing required option {key}"))
    }
}

// Split at the first '=' so the path can contain spaces and further '=' signs.
fn options<'a>(args: &'a [OsString], keys: &[&str], switch: Option<&str>) -> Result<Options<'a>> {
    let mut paths = BTreeMap::new();
    let mut enabled = false;
    for arg in args {
        if switch.is_some_and(|flag| arg == flag) {
            ensure!(!enabled, "duplicate option {}", arg.display());
            enabled = true;
            continue;
        }
        let (key, value) = arg
            .to_str()
            .context("options must be UTF-8")?
            .split_once('=')
            .with_context(|| format!("expected --option=value, got {}", arg.display()))?;
        ensure!(keys.contains(&key), "unknown option {key}");
        ensure!(!value.is_empty(), "empty path for {key}");
        ensure!(
            paths.insert(key, Path::new(value)).is_none(),
            "duplicate option {key}"
        );
    }
    Ok(Options { paths, enabled })
}

fn output_file(bundle: &DawnBundleParser, name: &Path) -> Result<()> {
    io::copy(&mut bundle.open_file(name)?, &mut io::stdout().lock())?;
    Ok(())
}

fn read_requests(bundle: &DawnBundleParser) -> Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let name = line?;
        match bundle.open_file(name) {
            Ok(mut reader) => {
                writeln!(out, "OK {}", reader.len())?;
                // The payload may include newlines or NULs. Stop on a decoding
                // error rather than writing another header into a partial frame.
                io::copy(&mut reader, &mut out)?;
            }
            Err(error) => writeln!(out, "ERR {}", error.to_string().escape_debug())?,
        }
        out.flush()?;
    }
    Ok(())
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let command = args.next().unwrap_or_else(|| "--help".into());
    let args: Vec<_> = args.collect();
    match (command.to_str(), args.as_slice()) {
        (Some("create"), [kind, args @ ..]) if kind == "base" => {
            let opts = options(args, &["--dir", "--output"], None)?;
            generate(
                opts.required("--dir")?,
                opts.required("--output")?,
                None,
                false,
            )
        }
        (Some("create"), [kind, args @ ..]) if kind == "diff" => {
            let opts = options(args, &["--dir", "--base-path", "--output"], Some("--full"))?;
            generate(
                opts.required("--dir")?,
                opts.required("--output")?,
                Some(opts.required("--base-path")?),
                opts.enabled,
            )
        }
        (Some("check"), args) => {
            let opts = options(args, &["--file-path"], None)?;
            DawnBundleParser::check(opts.required("--file-path")?)
        }
        (Some("inspect"), args) => {
            let opts = options(args, &["--file-path", "--base-path"], Some("--verbose"))?;
            DawnBundleParser::inspect(
                opts.required("--file-path")?,
                opts.paths.get("--base-path").copied(),
                opts.enabled,
            )
        }
        (Some("read"), args) => {
            let opts = options(
                args,
                &["--file-path", "--base-path", "--resource"],
                Some("--stream"),
            )?;
            let path = opts.required("--file-path")?;
            let base = opts.paths.get("--base-path").copied();
            let resource = opts.paths.get("--resource");
            if !opts.enabled && resource.is_none() {
                return menu::run(path, base);
            }
            ensure!(
                !opts.enabled || resource.is_none(),
                "--stream and --resource cannot be combined"
            );
            let bundle = match base {
                Some(base) => DawnBundleParser::open_with_base(path, base)?,
                None => DawnBundleParser::open(path)?,
            };
            match resource {
                Some(name) => output_file(&bundle, name),
                None => read_requests(&bundle),
            }
        }
        (Some("get"), [base, name]) => output_file(&DawnBundleParser::open(base)?, Path::new(name)),
        (Some("get"), [base, diff, name]) => output_file(
            &DawnBundleParser::open_with_base(diff, base)?,
            Path::new(name),
        ),
        (Some("payload"), [input, output]) => {
            DawnBundleParser::payload(Path::new(input), Path::new(output))
        }
        (Some("-h" | "--help" | "help"), []) => {
            println!("{USAGE}");
            Ok(())
        }
        (Some("--version" | "-V"), []) => {
            println!("DawnBundle {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("invalid command or arguments\n\n{USAGE}"),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
