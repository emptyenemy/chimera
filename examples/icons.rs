//! Export the same transparent mark for the native app, web UI and site.
//! Only maintainers changing the art need rsvg-convert installed.
use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let svg = root.join("assets/logo/chimera.svg");
    ensure!(
        Command::new("rsvg-convert")
            .args(["-w", "512", "-h", "512", "-o"])
            .arg(root.join("assets/logo/chimera.png"))
            .arg(&svg)
            .status()?
            .success(),
        "Cannot render desktop PNG"
    );
    let icon = ico(&svg)?;
    for dest in ["assets/logo/chimera.ico", "landing/public/favicon.ico"] {
        fs::write(root.join(dest), &icon)?;
    }
    for dest in [
        "landing/public/logo.svg",
        "landing/public/favicon.svg",
        "frontend/public/logo.svg",
    ] {
        fs::copy(&svg, root.join(dest))?;
    }
    Ok(())
}

fn ico(svg: &Path) -> Result<Vec<u8>> {
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    // ICO supports lossless PNG entries on every supported version of Windows.
    let mut icon = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = Vec::new();
    for size in sizes {
        let n = size.to_string();
        let image = Command::new("rsvg-convert")
            .args(["-w", &n, "-h", &n])
            .arg(svg)
            .output()?;
        ensure!(
            image.status.success() && image.stdout.starts_with(b"\x89PNG"),
            "Cannot render icon at {size}px"
        );
        let offset = 6 + sizes.len() * 16 + images.len();
        icon.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        icon.extend(u32::try_from(image.stdout.len())?.to_le_bytes());
        icon.extend(u32::try_from(offset)?.to_le_bytes());
        images.extend(image.stdout);
    }
    icon.extend(images);
    Ok(icon)
}
