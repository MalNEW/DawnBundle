//! Read resources on demand from DawnBundle archives.
//!
//! ```no_run
//! use dawnbundle::DawnBundleParser;
//! use std::io::Read;
//!
//! # fn main() -> anyhow::Result<()> {
//! let bundle = DawnBundleParser::open("patch.dbundle")?;
//! let title = bundle.read_file("title.txt")?;
//! let mut music = bundle.open_file("music/theme.ogg")?;
//! let mut buffer = [0; 4096];
//! let n = music.read(&mut buffer)?;
//! # Ok(())
//! # }
//! ```

mod bundle;
mod format;
mod generate;
mod reader;
mod sevenzip;

pub use bundle::{BundleEditor, DawnBundleParser};
pub use generate::generate;
pub use reader::ResourceReader;
