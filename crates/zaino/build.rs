//! Generates compile-time font tables, requiring every static OFL face.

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
    generated.push_str("const BUNDLED_FONT_FILES: [&[u8]; 5] = [\n");
    for name in FONT_FILES {
        let path = font_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        if !path.is_file() {
            return Err(format!("missing required static font assets/fonts/{name}").into());
        }
        writeln!(generated, "    include_bytes!({}),", path_literal(&path))?;
    }
    generated.push_str("];\n");

    fs::write(out_dir.join("bundled_fonts.rs"), generated)?;
    generate_icons(&manifest_dir, &out_dir)?;
    Ok(())
}

fn generate_icons(manifest_dir: &Path, out_dir: &Path) -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=assets/icons");
    let mut paths = fs::read_dir(manifest_dir.join("assets/icons"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort();

    let mut generated = String::from("const BUNDLED_ICONS: &[(&str, &[u8])] = &[\n");
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.extension().is_some_and(|ext| ext == "svg") {
            writeln!(
                generated,
                "    ({:?}, include_bytes!({})),",
                format!("icons/{name}"),
                path_literal(&path)
            )?;
        }
    }
    generated.push_str("];\n");
    fs::write(out_dir.join("bundled_icons.rs"), generated)?;
    Ok(())
}

fn path_literal(path: &Path) -> String {
    format!("{:?}", path.display().to_string())
}
