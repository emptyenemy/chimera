fn main() -> std::process::ExitCode {
    match chimera::update::apply_if_requested() {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::from(chimera::cli::main(
            std::env::args().skip(1).collect(),
        ) as u8),
        Err(e) => {
            eprintln!("{}", chimera::diagnostics::mask(&e.to_string()));
            std::process::ExitCode::FAILURE
        }
    }
}
