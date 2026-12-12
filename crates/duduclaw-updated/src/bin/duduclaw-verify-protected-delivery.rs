//! Offline verifier for the release owner. No install or publish entrypoints.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use duduclaw_isolation::update::Architecture;
    use duduclaw_updated::linux::bootstrap_verify::verify_private_delivery;
    use std::{path::Path, process::ExitCode};

    let args: Vec<_> = std::env::args_os().skip(1).take(3).collect();
    let [arch, directory] = args.as_slice() else {
        eprintln!("usage: duduclaw-verify-protected-delivery ARCH PRIVATE_DIRECTORY");
        return ExitCode::from(2);
    };
    let arch = match arch.to_str() {
        Some("x86_64") => Architecture::X86_64,
        Some("aarch64") => Architecture::Aarch64,
        _ => return ExitCode::from(2),
    };
    match verify_private_delivery(Path::new(directory), arch) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("protected delivery refused: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("duduclaw-verify-protected-delivery requires Linux");
    std::process::ExitCode::FAILURE
}
