//! Shared appearance preference used by the web UI, terminal chat, and desktop chrome.
//!
//! The file contains only validated theme identifiers. Web clients can change it through
//! the authenticated settings API; local CLI and desktop clients read the same data file.

#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "appearance.json";
#[cfg(test)]
const MAX_FILE_SIZE: u64 = 4096;

fn default_seasonal_effect() -> String {
    "auto".to_owned()
}

/// Selected appearance identifiers shared across Kalnor surfaces.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Appearance {
    /// `system`, `light`, or `dark`.
    pub theme: String,
    /// One of the web UI's supported light palette identifiers.
    pub palette_light: String,
    /// One of the web UI's supported dark palette identifiers.
    pub palette_dark: String,
    /// Seasonal composer overlay mode: `auto`, `off`, `winter`, or `new_year`.
    #[serde(default = "default_seasonal_effect")]
    pub seasonal_effect: String,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: "dark".to_owned(),
            palette_light: "kalnor-lime-light".to_owned(),
            palette_dark: "kalnor-lime-dark".to_owned(),
            seasonal_effect: default_seasonal_effect(),
        }
    }
}

impl Appearance {
    /// Reads and validates the shared appearance file; missing files use defaults.
    ///
    /// # Errors
    /// Returns an error for an unreadable, malformed, oversized, or unsupported file.
    pub fn load(data_dir: &Path) -> Result<(Self, bool), AppearanceError> {
        let Some(bytes) =
            crate::theme_pack::read_appearance_bytes(data_dir).map_err(AppearanceError::Theme)?
        else {
            return Ok((Self::default(), false));
        };
        let appearance: Self = serde_json::from_slice(&bytes).map_err(AppearanceError::Json)?;
        appearance.validate(data_dir)?;
        Ok((appearance, true))
    }

    /// Validates and atomically stores this appearance preference.
    ///
    /// # Errors
    /// Returns an error when the selection is unsupported or the file cannot be saved.
    pub fn save(&self, data_dir: &Path) -> Result<(), AppearanceError> {
        self.validate(data_dir)?;
        let guard = crate::theme_pack::registry_lock(data_dir).map_err(AppearanceError::Theme)?;
        self.validate(data_dir)?;
        let mut bytes = serde_json::to_vec(self).map_err(AppearanceError::Json)?;
        bytes.push(b'\n');
        guard
            .write_appearance(&bytes)
            .map_err(AppearanceError::Theme)?;
        Ok(())
    }

    /// Accent color as an ANSI 256-color index for the CLI status line and chat UI.
    #[must_use]
    pub fn terminal_accent(&self) -> u8 {
        let selected = if self.theme == "light" {
            &self.palette_light
        } else {
            &self.palette_dark
        };
        if let Ok(packs) = crate::theme_pack::builtin_themes()
            && let Some(pack) = packs.iter().find(|pack| &pack.id == selected)
            && let Some(color) = pack.colors.get("accent")
        {
            return ansi256(color);
        }
        if self.theme == "light" {
            match self.palette_light.as_str() {
                "github-light" => 33,
                "solarized-light" => 25,
                "catppuccin-latte" => 27,
                _ => 25,
            }
        } else {
            match self.palette_dark.as_str() {
                "monokai" | "kalnor-lime-dark" => 148,
                "catppuccin-mocha" => 75,
                "dracula" => 141,
                _ => 183,
            }
        }
    }

    /// Path to the global preference file inside Kalnor's data directory.
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(FILE_NAME)
    }

    fn validate(&self, data_dir: &Path) -> Result<(), AppearanceError> {
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            return Err(AppearanceError::InvalidPreference);
        }
        if !matches!(
            self.seasonal_effect.as_str(),
            "auto" | "off" | "winter" | "new_year"
        ) {
            return Err(AppearanceError::InvalidPreference);
        }
        for (id, mode, legacy) in [
            (
                &self.palette_light,
                crate::theme_pack::ThemeMode::Light,
                matches!(
                    self.palette_light.as_str(),
                    "werkbuch" | "github-light" | "solarized-light" | "catppuccin-latte"
                ),
            ),
            (
                &self.palette_dark,
                crate::theme_pack::ThemeMode::Dark,
                matches!(
                    self.palette_dark.as_str(),
                    "slate" | "monokai" | "catppuccin-mocha" | "dracula"
                ),
            ),
        ] {
            if !legacy
                && !crate::theme_pack::is_known(data_dir, id, mode)
                    .map_err(AppearanceError::Theme)?
            {
                return Err(AppearanceError::InvalidPreference);
            }
        }
        Ok(())
    }
}

/// Reads the configured palette's accent color for the CLI, using its neutral default on error.
#[must_use]
pub fn terminal_accent() -> u8 {
    crate::konfig::daten_verzeichnis_lesend()
        .ok()
        .and_then(|directory| {
            let (appearance, _) = Appearance::load(&directory).ok()?;
            let id = if appearance.theme == "light" {
                &appearance.palette_light
            } else {
                &appearance.palette_dark
            };
            Some(
                crate::theme_pack::get(&directory, id)
                    .ok()
                    .flatten()
                    .and_then(|pack| pack.colors.get("accent").cloned())
                    .map_or_else(|| appearance.terminal_accent(), |color| ansi256(&color)),
            )
        })
        .unwrap_or_else(|| Appearance::default().terminal_accent())
}

/// Quantizes validated sRGB to the stable xterm color cube/grayscale (not user-defined ANSI 0..15).
fn ansi256(color: &str) -> u8 {
    let rgb: Vec<i32> = [1..3, 3..5, 5..7]
        .into_iter()
        .map(|range| {
            color
                .get(range)
                .and_then(|value| i32::from_str_radix(value, 16).ok())
                .unwrap_or(0)
        })
        .collect();
    let mut best = (i32::MAX, 148_u8);
    for index in 16_u16..=255 {
        let candidate = if index < 232 {
            let n = usize::from(index - 16);
            let levels = [0, 95, 135, 175, 215, 255];
            [levels[n / 36], levels[n / 6 % 6], levels[n % 6]]
        } else {
            [8 + 10 * i32::from(index - 232); 3]
        };
        let distance = rgb
            .iter()
            .zip(candidate)
            .map(|(left, right)| (left - right).pow(2))
            .sum();
        if distance < best.0 {
            best = (distance, index as u8);
        }
    }
    best.1
}

/// Errors while reading, validating, or saving the shared appearance preference.
#[derive(Debug)]
pub enum AppearanceError {
    /// File access failed.
    Io(std::io::Error),
    /// JSON was malformed.
    Json(serde_json::Error),
    /// A selected package could not be loaded or writer synchronization failed.
    Theme(crate::theme_pack::ThemeError),
    /// The file is not a regular file or exceeds the size limit.
    InvalidFile,
    /// The file contains an unknown theme or palette identifier.
    InvalidPreference,
}

impl std::fmt::Display for AppearanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Theme(error) => write!(formatter, "appearance theme: {error}"),
            Self::Io(error) => write!(formatter, "appearance I/O: {error}"),
            Self::Json(error) => write!(formatter, "appearance JSON: {error}"),
            Self::InvalidFile => formatter.write_str("appearance file is invalid"),
            Self::InvalidPreference => formatter.write_str("appearance selection is invalid"),
        }
    }
}

impl std::error::Error for AppearanceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_preference_uses_lime_and_preserves_explicit_choices() {
        let directory = tempfile::tempdir().unwrap();
        let (default, configured) = Appearance::load(directory.path()).unwrap();
        assert!(!configured);
        assert_eq!(default.theme, "dark");
        assert_eq!(default.palette_dark, "kalnor-lime-dark");
        assert_eq!(
            default.terminal_accent(),
            ansi256(
                &crate::theme_pack::builtin_themes()
                    .unwrap()
                    .into_iter()
                    .find(|p| p.id == default.palette_dark)
                    .unwrap()
                    .colors["accent"]
            )
        );
        assert!(!Appearance::path(directory.path()).exists());

        let explicit = Appearance {
            theme: "system".to_owned(),
            palette_dark: "slate".to_owned(),
            ..default
        };
        explicit.save(directory.path()).unwrap();
        assert_eq!(
            Appearance::load(directory.path()).unwrap(),
            (explicit, true)
        );
    }

    #[test]
    fn round_trips_supported_choices_and_rejects_unknown_palette() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let choice = Appearance {
            theme: "dark".to_owned(),
            palette_light: "solarized-light".to_owned(),
            palette_dark: "dracula".to_owned(),
            seasonal_effect: "winter".to_owned(),
        };
        choice.save(directory.path()).expect("save appearance");
        assert_eq!(Appearance::load(directory.path()).unwrap(), (choice, true));
        // Backward compatibility: legacy appearance.json without seasonal_effect defaults to auto.
        fs::write(
            Appearance::path(directory.path()),
            r#"{"theme":"dark","palette_light":"solarized-light","palette_dark":"dracula"}"#,
        )
        .expect("legacy selection");
        let (legacy, configured) = Appearance::load(directory.path()).expect("legacy load");
        assert!(configured);
        assert_eq!(legacy.seasonal_effect, "auto");
        // Reject unknown seasonal_effect values.
        fs::write(
            Appearance::path(directory.path()),
            r#"{"theme":"dark","palette_light":"solarized-light","palette_dark":"dracula","seasonal_effect":"halloween"}"#,
        )
        .expect("invalid seasonal");
        assert!(matches!(
            Appearance::load(directory.path()),
            Err(AppearanceError::InvalidPreference)
        ));
        fs::write(
            Appearance::path(directory.path()),
            r#"{"theme":"dark","palette_light":"workbook","palette_dark":"dracula"}"#,
        )
        .expect("invalid selection");
        assert!(matches!(
            Appearance::load(directory.path()),
            Err(AppearanceError::InvalidPreference)
        ));
    }

    #[test]
    fn refuses_symlinks_and_oversized_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("target.json");
        fs::write(&target, serde_json::to_vec(&Appearance::default()).unwrap()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, Appearance::path(directory.path())).unwrap();
            assert!(Appearance::load(directory.path()).is_err());
            fs::remove_file(Appearance::path(directory.path())).unwrap();
        }
        fs::write(
            Appearance::path(directory.path()),
            vec![b' '; (MAX_FILE_SIZE + 1) as usize],
        )
        .unwrap();
        assert!(Appearance::load(directory.path()).is_err());
    }
}
