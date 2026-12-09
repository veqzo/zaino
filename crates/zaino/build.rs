//! Generates compile-time font tables, embedding only the OFL files present at build time.

use std::env;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const FONT_FILES: [&str; 5] = [
    "Figtree-Regular.ttf",
    "Figtree-Medium.ttf",
    "Figtree-SemiBold.ttf",
    "GeistMono-Regular.ttf",
    "GeistMono-Medium.ttf",
];

fn main() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let font_dir = manifest_dir.join("assets").join("fonts");
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);

    println!("cargo:rerun-if-changed=assets/fonts");

    let mut generated = String::new();
    generated.push_str(
        "/// Expected OFL font filenames under `assets/fonts/` (`DESIGN.md` §2).\n\
         pub const EXPECTED_FONT_FILES: [&str; 5] = [\n",
    );
    for name in FONT_FILES {
        writeln!(generated, "    {name:?},")?;
    }
    generated.push_str(
        "];\n\n\
         /// Embedded font payloads, with `None` for files absent at build time.\n\
         pub const BUNDLED_FONT_FILES: [(&str, Option<&'static [u8]>); 5] = [\n",
    );
    for name in FONT_FILES {
        let path = font_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_file() {
            writeln!(
                generated,
                "    ({name:?}, Some(include_bytes!({}))),",
                path_literal(&path)
            )?;
        } else {
            writeln!(generated, "    ({name:?}, None),")?;
        }
    }
    generated.push_str("];\n");

    fs::write(out_dir.join("bundled_fonts.rs"), generated)?;
    Ok(())
}

fn path_literal(path: &Path) -> String {
    format!("{:?}", path.display().to_string())
}
