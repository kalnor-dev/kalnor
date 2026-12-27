//! Einstieg des kalnor-Binarys.

#[cfg(not(windows))]
#[path = "main_linux.rs"]
mod plattform;
#[cfg(windows)]
#[path = "main_windows.rs"]
mod plattform;

fn main() -> std::process::ExitCode {
    plattform::main()
}
