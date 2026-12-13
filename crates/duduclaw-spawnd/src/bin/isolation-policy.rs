#[cfg(target_os = "linux")]
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Err(error) = duduclaw_spawnd::installed::claude_policy::run(&args) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("duduclaw-isolation-policy requires native Linux");
    std::process::exit(1);
}
