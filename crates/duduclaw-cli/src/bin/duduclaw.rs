//! CE binary entry point — delegates to `duduclaw_cli::entry_point_blocking`,
//! which runs the CLI on a thread with a 32 MiB stack (the OS main thread is
//! 1 MiB on Windows and overflowed inside `mcp-server`).

#[cfg(any(target_os = "linux", all(test, unix)))]
#[path = "../pid1_init.rs"]
mod pid1_init;

fn main() {
    #[cfg(target_os = "linux")]
    pid1_init::maybe_run();
    duduclaw_cli::entry_point_blocking();
}
