fn main() {
    #[cfg(feature = "desktop")]
    tauri_build::build();
    #[cfg(not(feature = "desktop"))]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/logo/chimera.ico");
        println!("cargo:rerun-if-changed=chimera.rc");
        embed_resource::compile_for("chimera.rc", ["chimera"], embed_resource::NONE)
            .manifest_required()
            .expect("Windows application icon");
    }
    println!("cargo:rerun-if-changed=build.rs");
    if let Some(version) = std::env::var_os("RUSTC")
        .and_then(|rustc| {
            std::process::Command::new(rustc)
                .arg("--version")
                .output()
                .ok()
        })
        .filter(|o| o.status.success())
    {
        println!(
            "cargo:rustc-env=CHIMERA_RUSTC_VERSION={}",
            String::from_utf8_lossy(&version.stdout).trim()
        );
    }
}
