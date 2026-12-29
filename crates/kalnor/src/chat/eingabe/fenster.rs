//! Terminalabmessungen über `tcgetwinsize` ohne Scroll-Region-Hacks.

/// Liest die aktuellen Zeilen- und Spaltenzahlen von `stderr`.
pub(super) fn abmessungen() -> Option<(u16, u16)> {
    let mass = rustix::termios::tcgetwinsize(std::io::stderr()).ok()?;
    Some((mass.ws_row, mass.ws_col))
}
