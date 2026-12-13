//! Regenerate the bundled strategy files from an explicit local checkout.
use anyhow::{Context as _, Result, ensure};
use std::path::PathBuf;
fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let source = PathBuf::from(args.next().context("missing Flowseal source")?);
    let dest = PathBuf::from(args.next().context("missing output folder")?);
    ensure!(args.next().is_none(), "Expected two directories");
    let n = chimera::components::regenerate_flowseal(&source, &dest)?;
    println!("{n} resource files updated");
    Ok(())
}
