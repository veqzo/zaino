use std::path::Path;

use base64::Engine as _;
use zaino_harness::{GenerationPlan, PlannedFile, PlannedJsonPatch};

mod hooks;
mod plans;
mod warnings;

fn find_file<'a>(plan: &'a GenerationPlan, target: &Path) -> Option<&'a PlannedFile> {
    plan.files.iter().find(|file| file.target_path == target)
}

fn find_patch<'a>(plan: &'a GenerationPlan, target: &Path) -> Option<&'a PlannedJsonPatch> {
    plan.json_patches
        .iter()
        .find(|patch| patch.target_path == target)
}

fn decode_powershell_encoded_command(wrapped: &str) -> Result<String, String> {
    let b64 = wrapped
        .strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")
        .ok_or_else(|| format!("missing PowerShell EncodedCommand prefix: {wrapped}"))?;
    let utf16_le = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|err| format!("invalid base64: {err}"))?;
    let (chunks, rem) = utf16_le.as_chunks::<2>();
    if !rem.is_empty() {
        return Err(format!(
            "UTF-16LE byte count must be even, got {}",
            utf16_le.len()
        ));
    }
    let units: Vec<u16> = chunks.iter().map(|&c| u16::from_le_bytes(c)).collect();
    String::from_utf16(&units).map_err(|err| format!("invalid UTF-16LE: {err}"))
}
