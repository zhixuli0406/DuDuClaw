//! Offline verifier for the release owner. No install or publish entrypoints.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use duduclaw_isolation::update::Architecture;
    use duduclaw_updated::linux::bootstrap_verify::{verify_private_delivery, verify_private_initial_root};
    use std::{path::Path, process::ExitCode};

    let args: Vec<_> = std::env::args_os().skip(1).take(5).collect();
    if let [command, root, signatures, pin] = args.as_slice() {
        if command.to_str() == Some("--verify-initial-root") {
            let Some(pin) = pin.to_str() else { return ExitCode::from(2); };
            return match verify_private_initial_root(Path::new(root), Path::new(signatures), pin) {
                Ok(digest) => {
                    println!("verified initial production root sha256 {}", hex::encode(digest.0));
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("initial production root refused: {error}");
                    ExitCode::FAILURE
                }
            };
        }
    }
    let [arch, directory] = args.as_slice() else {
        eprintln!("usage: duduclaw-verify-protected-delivery ARCH PRIVATE_DIRECTORY");
        eprintln!("       duduclaw-verify-protected-delivery --verify-initial-root ROOT_JSON ROOT_SIGNATURES APPROVED_PIN");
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
