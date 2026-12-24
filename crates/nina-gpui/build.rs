//! Compress the six verified default faces together so repeated outlines share history.

use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=../../mise-tasks/fonts.py");
    println!("cargo::rerun-if-changed=fonts/nugu");
    let status = Command::new("python")
        .arg("../../mise-tasks/fonts.py")
        .arg("--embed")
        .status()?;
    if !status.success() {
        return Err("Nugu bootstrap failed; see `mise run fonts`".into());
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let bytes = std::fs::read(out.join("nugu.bin"))?;
    let mut compressor = zstd::bulk::Compressor::new(10)?;
    compressor.set_parameter(zstd::zstd_safe::CParameter::WindowLog(24))?;
    std::fs::write(out.join("nugu.zst"), compressor.compress(&bytes)?)?;
    Ok(())
}
