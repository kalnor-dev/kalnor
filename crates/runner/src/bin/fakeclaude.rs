//! Test-Hilfsbinary fuer den Linux-Supervisor.

#[cfg(target_os = "linux")]
#[path = "fakeclaude/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("Dieses Test-Hilfsbinary benoetigt den Linux-Supervisor.");
    std::process::ExitCode::FAILURE
}
