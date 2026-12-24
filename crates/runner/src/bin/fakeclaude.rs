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
    eprintln!("This test helper binary requires the Linux supervisor.");
    std::process::ExitCode::FAILURE
}
