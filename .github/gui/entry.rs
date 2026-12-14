// Included in the release build only. Share profile discovery with the app,
// but never forward process arguments to the command dispatcher.
pub fn run_gui() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (mode, profile) = match args.as_slice() {
        [] => ("--window", None),
        [flag] if flag == "--window" => ("--window", None),
        [flag] if flag == "--tray" => ("--tray", None),
        // Existing desktop autostart entries supply an explicit profile.
        [flag, path, mode] if flag == "--root" && (mode == "--tray" || mode == "--headless") => {
            ("--tray", Some(PathBuf::from(path)))
        }
        #[cfg(target_os = "macos")]
        [arg] if arg.to_str().is_some_and(|s| s.starts_with("-psn_")) => ("--window", None),
        _ => return 2,
    };
    let root = profile.or_else(|| {
        std::env::var_os("CHIMERA_ROOT")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    });
    let root = match root {
        Some(dir) => dir,
        None => {
            let Ok(exe) = std::env::current_exe() else {
                return 1;
            };
            let Some(dir) = exe.parent() else { return 1 };
            #[cfg(target_os = "macos")]
            let Ok(dir) = crate::update::bundle::application_root(dir) else {
                return 1;
            };
            dir.to_path_buf()
        }
    };
    let mut ctx = Context::new(root);
    if parse_globals(&mut ctx, Vec::new()).is_err() {
        return 1;
    }
    match host::launch(&ctx, mode) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{}", diagnostics::mask(&e.to_string()));
            1
        }
    }
}
