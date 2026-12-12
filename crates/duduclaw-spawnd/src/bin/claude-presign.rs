#[cfg(not(all(target_os = "linux", debug_assertions)))]
compile_error!("duduclaw-claude-presign requires a private debug build on native Linux");

#[cfg(all(target_os = "linux", debug_assertions))]
fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if let Err(error) = duduclaw_spawnd::installed::claude_policy::preflight(&arguments) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
