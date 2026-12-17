//! Embed the verified desktop font inventory in every Nina executable.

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
    Ok(())
}
