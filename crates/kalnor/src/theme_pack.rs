//! Validated, data-only theme packages shared by the UI and local clients.
//!
//! Packages contain sRGB hex colors and bounded SVG path data, never CSS, markup,
//! scripts, URLs, fonts, or executable files. Structural JSON Schema validation is
//! complemented by UTF-8 byte bounds and semantic color contrast checks here.
//! Registry mutations use one locked, atomically replaced file; selection lives
//! separately, so callers must serialize selection changes against removals.

mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use store::{
    RegistryLock, catalog, get, import, is_known, read_appearance_bytes, registry_lock, remove,
    remove_checked, restore_builtins,
};

/// Maximum serialized size of one import/export package, including icon paths.
pub const MAX_PACKAGE_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of a package's human-readable name.
pub const MAX_NAME_BYTES: usize = 80;
/// Exact semantic color roles accepted by version 1.
pub const COLOR_ROLES: [&str; 27] = [
    "background",
    "surface",
    "surface_alt",
    "hover",
    "border",
    "border_strong",
    "text",
    "text_muted",
    "text_subtle",
    "accent",
    "accent_hover",
    "accent_text",
    "selection",
    "selection_text",
    "selection_border",
    "info",
    "info_surface",
    "info_text",
    "success",
    "error",
    "error_surface",
    "warning",
    "warning_surface",
    "diff_add",
    "diff_add_surface",
    "diff_remove",
    "diff_remove_surface",
];

/// Light and dark packages have separate identities and contrast assumptions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// A light background with dark text and appropriately darkened accents.
    Light,
    /// A dark background with light text and appropriately lightened accents.
    Dark,
}

/// A portable version-1 theme package; absent icons inherit Kalnor's base set.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThemePack {
    /// Wire version, currently exactly `1`.
    pub version: u32,
    /// Stable ASCII identifier, never interpreted as a filesystem path.
    pub id: String,
    /// Human-readable name, 1..=80 UTF-8 bytes and no control characters.
    pub name: String,
    /// Which appearance slot this package can occupy.
    pub mode: ThemeMode,
    /// All 27 semantic roles, each a lowercase opaque `#rrggbb` sRGB value.
    pub colors: BTreeMap<String, String>,
    /// Overrides by fixed sprite identifier; values are path data in a 24x24 viewbox.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub icons: BTreeMap<String, Vec<String>>,
}

impl ThemePack {
    /// Parses a bounded package and validates all structural and semantic rules.
    ///
    /// # Errors
    /// Rejects oversized or malformed JSON, unknown fields, unsupported versions,
    /// invalid identifiers/names/colors/paths, and insufficient contrast.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ThemeError> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(ThemeError::SizeLimit);
        }
        let pack: Self = serde_json::from_slice(bytes).map_err(ThemeError::Json)?;
        pack.validate()?;
        Ok(pack)
    }

    /// Serializes an export only after revalidating its data and byte budget.
    ///
    /// # Errors
    /// Returns validation or serialization errors, including the 64-KiB budget.
    pub fn to_json(&self) -> Result<Vec<u8>, ThemeError> {
        self.validate()?;
        serde_json::to_vec(self).map_err(ThemeError::Json)
    }

    /// Validates a package independently of its entry point or transport.
    ///
    /// # Errors
    /// Rejects invalid metadata, incomplete/extra roles, active content in icons,
    /// insufficient contrast, or a compact serialized size above 64 KiB.
    pub fn validate(&self) -> Result<(), ThemeError> {
        if self.version != 1 {
            return Err(ThemeError::Version);
        }
        if !valid_id(&self.id) {
            return Err(ThemeError::Identifier);
        }
        if self.name.is_empty()
            || self.name.len() > MAX_NAME_BYTES
            || self.name.trim().is_empty()
            || self.name.chars().any(char::is_control)
        {
            return Err(ThemeError::Name);
        }
        if self.colors.len() != COLOR_ROLES.len()
            || COLOR_ROLES
                .iter()
                .any(|key| !self.colors.contains_key(*key))
        {
            return Err(ThemeError::Roles);
        }
        if self
            .colors
            .values()
            .any(|value| parse_color(value).is_none())
        {
            return Err(ThemeError::Color);
        }
        validate_icons(&self.icons)?;
        let known_icons = default_icons()?;
        if self
            .icons
            .keys()
            .any(|name| !known_icons.contains_key(name))
        {
            return Err(ThemeError::Icons);
        }
        self.check_contrast()?;
        if serde_json::to_vec(self).map_err(ThemeError::Json)?.len() > MAX_PACKAGE_BYTES {
            return Err(ThemeError::SizeLimit);
        }
        Ok(())
    }

    fn check_contrast(&self) -> Result<(), ThemeError> {
        const SURFACES: [&str; 4] = ["background", "surface", "surface_alt", "hover"];
        for foreground in [
            "text",
            "text_muted",
            "text_subtle",
            "accent",
            "accent_hover",
        ] {
            for background in SURFACES {
                self.contrast_pair(foreground, background, 4.5)?;
            }
        }
        for background in ["accent", "accent_hover"] {
            self.contrast_pair("accent_text", background, 4.5)?;
        }
        self.contrast_pair("selection_text", "selection", 4.5)?;
        self.contrast_pair("selection_border", "selection", 3.0)?;
        self.contrast_pair("info_text", "info_surface", 4.5)?;
        for background in SURFACES {
            self.contrast_pair("border_strong", background, 3.0)?;
            self.contrast_pair("selection_border", background, 3.0)?;
        }
        for foreground in [
            "info",
            "success",
            "error",
            "warning",
            "diff_add",
            "diff_remove",
        ] {
            for background in SURFACES {
                self.contrast_pair(foreground, background, 4.5)?;
            }
        }
        for (foreground, background) in [
            ("error", "error_surface"),
            ("warning", "warning_surface"),
            ("diff_add", "diff_add_surface"),
            ("diff_remove", "diff_remove_surface"),
        ] {
            self.contrast_pair(foreground, background, 4.5)?;
        }
        Ok(())
    }

    fn contrast_pair(
        &self,
        foreground: &'static str,
        background: &'static str,
        minimum: f64,
    ) -> Result<(), ThemeError> {
        let get_luminance = |role: &str| {
            self.colors
                .get(role)
                .and_then(|color| parse_color(color))
                .map(luminance)
                .ok_or(ThemeError::Color)
        };
        let foreground_luminance = get_luminance(foreground)?;
        let background_luminance = get_luminance(background)?;
        let ratio = (foreground_luminance.max(background_luminance) + 0.05)
            / (foreground_luminance.min(background_luminance) + 0.05);
        // Do not round ratios at the acceptance boundary (WCAG 2.2).
        if ratio < minimum {
            return Err(ThemeError::Contrast {
                foreground,
                background,
            });
        }
        Ok(())
    }
}

pub(super) fn valid_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 48
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn parse_color(value: &str) -> Option<[u8; 3]> {
    let bytes = value.as_bytes();
    if bytes.len() != 7
        || bytes[0] != b'#'
        || !bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        return None;
    }
    Some([
        u8::from_str_radix(&value[1..3], 16).ok()?,
        u8::from_str_radix(&value[3..5], 16).ok()?,
        u8::from_str_radix(&value[5..7], 16).ok()?,
    ])
}

fn luminance(color: [u8; 3]) -> f64 {
    let linear = color.map(|channel| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
}

/// Returns black or white, whichever has the higher unrounded WCAG contrast.
///
/// Both are opaque sRGB foregrounds. For every valid background, the selected
/// foreground reaches at least 4.5:1; callers use this for badges and filled icons.
///
/// # Errors
/// Rejects anything outside the canonical lowercase `#rrggbb` color syntax.
pub fn foreground_on(color: &str) -> Result<&'static str, ThemeError> {
    let value = parse_color(color).map(luminance).ok_or(ThemeError::Color)?;
    let black = (value + 0.05) / 0.05;
    let white = 1.05 / (value + 0.05);
    Ok(if black >= white { "#000000" } else { "#ffffff" })
}

fn validate_icons(icons: &BTreeMap<String, Vec<String>>) -> Result<(), ThemeError> {
    if icons.len() > 80 {
        return Err(ThemeError::Icons);
    }
    for (name, paths) in icons {
        if !valid_id(name) || paths.is_empty() || paths.len() > 8 {
            return Err(ThemeError::Icons);
        }
        for path in paths {
            let starts_with_move = path.starts_with('M') || path.starts_with('m');
            if path.is_empty()
                || path.len() > 4096
                || !starts_with_move
                || !path.bytes().any(|byte| byte.is_ascii_digit())
                || !path.bytes().all(|byte| {
                    byte.is_ascii_digit() || b"MmLlHhVvCcSsQqTtAaZz., +-".contains(&byte)
                })
            {
                return Err(ThemeError::Icons);
            }
        }
    }
    Ok(())
}

/// Returns the SHA-256 revision of the validated canonical compact package JSON.
///
/// The digest covers the original icon overrides, not a rendering-time merge with
/// the default icon set. It binds a destructive request to the exact reviewed pack.
///
/// # Errors
/// Returns package validation or serialization errors.
pub fn revision(pack: &ThemePack) -> Result<String, ThemeError> {
    use sha2::{Digest, Sha256};
    Ok(Sha256::digest(pack.to_json()?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Loads and validates the immutable bundled catalog; this never reads user files.
///
/// # Errors
/// Returns a build-data error for malformed, duplicate, or invalid bundled packages.
pub fn builtin_themes() -> Result<Vec<ThemePack>, ThemeError> {
    let packs: Vec<ThemePack> =
        serde_json::from_str(include_str!("../../../config/themes.v1.json"))
            .map_err(ThemeError::Json)?;
    let mut ids = BTreeSet::new();
    for pack in &packs {
        pack.validate()?;
        if !ids.insert(&pack.id) {
            return Err(ThemeError::Registry);
        }
    }
    Ok(packs)
}

/// Loads Kalnor's original base symbols, used for missing per-package overrides.
///
/// # Errors
/// Returns an error when the compiled icon data violates the package path contract.
pub fn default_icons() -> Result<BTreeMap<String, Vec<String>>, ThemeError> {
    let icons = serde_json::from_str(include_str!("../../../config/icons.v1.json"))
        .map_err(ThemeError::Json)?;
    validate_icons(&icons)?;
    Ok(icons)
}

/// Finds an active package with the given ID, returning `false` for a wrong slot.
///
/// # Errors
/// Returns registry I/O or validation errors; missing IDs are not treated as errors.
pub fn matches_mode(data_dir: &Path, id: &str, mode: ThemeMode) -> Result<bool, ThemeError> {
    Ok(get(data_dir, id)?.is_some_and(|pack| pack.mode == mode))
}

/// Errors at the package trust boundary; displays never include supplied values or paths.
#[derive(Debug)]
pub enum ThemeError {
    /// File access, locking, syncing, or atomic publication failed.
    Io(std::io::Error),
    /// Atomic publication completed but syncing its directory failed.
    PublicationSync(std::io::Error),
    /// JSON was malformed or had fields outside the frozen wire format.
    Json(serde_json::Error),
    /// A symlink, directory, device, or other unsupported file was encountered.
    InvalidFile,
    /// A package, registry, icon list, or import count exceeded a documented limit.
    SizeLimit,
    /// The package or registry version is not supported.
    Version,
    /// An identifier is not a bounded ASCII token.
    Identifier,
    /// A human-readable name exceeds the UTF-8 byte bound or contains controls.
    Name,
    /// The complete, exact semantic color role set is required.
    Roles,
    /// Only lowercase opaque sRGB hex colors are accepted.
    Color,
    /// Icon names, counts, or path data violate the non-executable path contract.
    Icons,
    /// A role pair does not reach the unrounded minimum contrast.
    Contrast {
        /// Foreground role name that failed the contrast check.
        foreground: &'static str,
        /// Background role name that failed the contrast check.
        background: &'static str,
    },
    /// The registry is internally inconsistent (e.g. duplicate or unknown hidden IDs).
    Registry,
    /// An immutable builtin or installed custom package already has the requested ID.
    Conflict,
    /// An expected package revision is not a lowercase 64-digit SHA-256 token.
    Revision,
    /// A requested package is not installed or is already hidden.
    NotFound,
    /// A package is selected in either appearance slot or is a protected default.
    InUse,
}

impl fmt::Display for ThemeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Io(_) => "theme storage operation failed",
            Self::PublicationSync(_) => "theme was published but durability could not be confirmed",
            Self::Json(_) => "theme JSON is invalid",
            Self::InvalidFile => "theme storage requires regular files and a real directory",
            Self::SizeLimit => "theme package or storage limit exceeded",
            Self::Version => "theme version is unsupported",
            Self::Identifier => "theme identifier is invalid",
            Self::Name => "theme name is invalid",
            Self::Roles => "theme color roles are incomplete or unknown",
            Self::Color => "theme colors must be lowercase #rrggbb",
            Self::Icons => "theme icon path data is invalid",
            Self::Contrast { .. } => "theme color contrast is insufficient",
            Self::Registry => "theme registry is inconsistent",
            Self::Conflict => "theme identifier is already installed",
            Self::Revision => "theme revision is invalid",
            Self::NotFound => "theme package is not installed",
            Self::InUse => "theme package is selected or is a protected default",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ThemeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) | Self::PublicationSync(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests;
