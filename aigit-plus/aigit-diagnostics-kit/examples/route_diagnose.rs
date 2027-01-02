//! Check candidate paths against a single failed Cargo run in an isolated replay.
use aigit_diagnostics_kit::cargo::{build_input, metadata_command, resolve};
use aigit_diagnostics_kit::cargo_output;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::current_dir()?;
    let failed = cargo_output(io::stdin().lock()).failed_packages;
    let output = metadata_command(&root).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let resolved = resolve(&root, &output.stdout).ok_or("cannot resolve Cargo workspace")?;
    let mut disjoint = BTreeMap::new();
    for path in std::env::args().skip(1) {
        let verdict = if failed.is_empty() || build_input(Path::new(&path)) {
            None
        } else {
            resolved
                .graph
                .disjoint(&failed, std::slice::from_ref(&path))
        };
        disjoint.insert(path, verdict);
    }
    serde_json::to_writer(io::stdout().lock(), &disjoint)?;
    Ok(())
}
