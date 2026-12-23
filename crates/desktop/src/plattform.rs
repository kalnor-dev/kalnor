//! Zielsystem und kleine, systemunabhaengige Hilfen der Backends (damit sie auf jedem System
//! getestet werden koennen, auch wenn nur ein Backend gebaut wird).

/// Betriebssystem, fuer das gebaut wurde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// Linux (AT-SPI, KWin, optional Portal/PipeWire).
    Linux,
    /// Windows (UI Automation).
    Windows,
    /// macOS (AXUIElement).
    MacOs,
}

impl System {
    /// Das System dieses Programms.
    #[cfg(target_os = "windows")]
    pub const AKTUELL: Self = Self::Windows;
    /// Das System dieses Programms.
    #[cfg(target_os = "macos")]
    pub const AKTUELL: Self = Self::MacOs;
    /// Das System dieses Programms.
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    pub const AKTUELL: Self = Self::Linux;

    /// Liefert den kleingeschriebenen Systemnamen (`"linux"`, `"windows"`, `"macos"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::MacOs => "macos",
        }
    }
}

/// App-ID unter Windows: Dateiname der Programmdatei, klein geschrieben (`C:\x\Notepad.EXE` ->
/// `notepad.exe`). Leer, wenn der Pfad keinen Dateinamen hat. Beide Trennzeichen zaehlen.
#[must_use]
pub fn exe_id(pfad: &str) -> String {
    pfad.rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// AppUserModelID (Store-Apps) als zweite Kennung: klein geschrieben, ohne Leere und Steuerzeichen.
#[must_use]
pub fn aumid_id(aumid: &str) -> String {
    aumid
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_id_nimmt_den_dateinamen() {
        assert_eq!(exe_id(r"C:\Windows\System32\CMD.EXE"), "cmd.exe");
        assert_eq!(exe_id("C:/Program Files/X/App.exe"), "app.exe");
        assert_eq!(exe_id("notepad.exe"), "notepad.exe");
        assert_eq!(exe_id(r"C:\dir\"), "");
        assert_eq!(exe_id(""), "");
    }

    #[test]
    fn aumid_ohne_steuerzeichen() {
        assert_eq!(aumid_id(" Microsoft.X_8we!App\n"), "microsoft.x_8we!app");
    }

    #[test]
    fn aktuelles_system_ist_eindeutig() {
        let n = System::AKTUELL.name();
        assert!(["linux", "windows", "macos"].contains(&n));
    }
}
