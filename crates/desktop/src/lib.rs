//! `kalnor-desktop-mcp`: Stdio-MCP-Server, der eine App des Desktops bedient: im Hintergrund ueber
//! die Barrierefreiheits-Schnittstelle des Systems (Linux AT-SPI, Windows UI Automation, macOS
//! AXUIElement) oder, nur unter Linux, per Bild und Eingaben in einem vom Menschen im KDE-Portaldialog
//! freigegebenen Fenster.
//!
//! Gemeinsamer Kern (systemunabhaengig, auf jedem System gleich getestet): `konfig` (Einschalter, Modus,
//! Listen, Fristen), `sperre` (feste, Vorgabe- und eigene Sperre je System, zentrale Pruefung), `fenster`
//! (Fensterdaten), `a11y` (Baumdaten, Passwortfelder), `knoten_id` (Kennungen von Elementen ausserhalb
//! von AT-SPI), `plattform` (System, Hilfen), `eingabe`, `bild`, `sitzung` (alle Pruefungen,
//! backend-unabhaengig, Zeitlimit, Audit, Auftragsfreigabe), `mcp` (JSON-RPC), `installiert`.
//!
//! Backends (je Zielsystem genau eines, ueber `Backend` in `sitzung`):
//! - Linux: `kwin` (Fenster), `atspi` (Hintergrund), `portal`/`grab` (Pixelweg, Feature `portal`)
//! - Windows: `windows` (Fenster und UI Automation)
//! - macOS: `macos` (Fenster und Accessibility-API)

pub mod a11y;
#[cfg(target_os = "linux")]
pub mod atspi;
pub mod bild;
pub mod eingabe;
pub mod fehler;
pub mod fenster;
#[cfg(all(target_os = "linux", feature = "portal"))]
pub mod grab;
pub mod installiert;
pub mod knoten_id;
pub mod konfig;
#[cfg(target_os = "linux")]
pub mod kwin;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod mcp;
pub mod plattform;
#[cfg(all(target_os = "linux", feature = "portal"))]
pub mod portal;
pub mod sitzung;
pub mod sperre;
#[cfg(windows)]
pub mod windows;
