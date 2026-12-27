//! Bounded theme registry with atomic publication and cross-process writer locking.
//!
//! The data directory is opened once and file operations are relative to that
//! directory on Unix. Final symlinks and special files are never read or followed.
//! The lock file is stable across registry replacements. Readers need no lock:
//! they see a complete old or new snapshot. Failures before rename preserve the old
//! snapshot. A directory-sync failure after rename reports uncertain durability
//! without rolling back or deleting the already complete published snapshot.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::{ThemeError, ThemeMode, ThemePack, builtin_themes, valid_id};

const REGISTRY_NAME: &str = "theme-packs.json";
const LOCK_NAME: &str = "theme-packs.lock";
const APPEARANCE_NAME: &str = "appearance.json";
const MAX_APPEARANCE_BYTES: u64 = 4096;
const MAX_REGISTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_CUSTOM_PACKS: usize = 64;
static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    custom: Vec<ThemePack>,
    hidden: Vec<String>,
}

impl Registry {
    fn empty() -> Self {
        Self {
            version: 1,
            custom: Vec::new(),
            hidden: Vec::new(),
        }
    }

    fn validate(&self, builtins: &[ThemePack]) -> Result<(), ThemeError> {
        if self.version != 1 {
            return Err(ThemeError::Version);
        }
        if self.custom.len() > MAX_CUSTOM_PACKS || self.hidden.len() > builtins.len() {
            return Err(ThemeError::SizeLimit);
        }
        let builtin_ids: BTreeSet<_> = builtins.iter().map(|pack| pack.id.as_str()).collect();
        let mut custom_ids = BTreeSet::new();
        for pack in &self.custom {
            pack.validate()?;
            if !custom_id(&pack.id) {
                return Err(ThemeError::Registry);
            }
            if builtin_ids.contains(pack.id.as_str()) || !custom_ids.insert(pack.id.as_str()) {
                return Err(ThemeError::Registry);
            }
        }
        let mut hidden_ids = BTreeSet::new();
        for id in &self.hidden {
            if matches!(id.as_str(), "kalnor-lime-light" | "kalnor-lime-dark")
                || !builtin_ids.contains(id.as_str())
                || !hidden_ids.insert(id.as_str())
            {
                return Err(ThemeError::Registry);
            }
        }
        Ok(())
    }
}

struct Directory {
    file: File,
}

impl Directory {
    fn open(path: &Path, create: bool) -> Result<Option<Self>, ThemeError> {
        if create {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path).map_err(ThemeError::Io)?;
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => {
                return Ok(None);
            }
            Err(error) => return Err(ThemeError::Io(error)),
        };
        if !metadata.file_type().is_dir() {
            return Err(ThemeError::InvalidFile);
        }
        #[cfg(not(windows))]
        let file = {
            use rustix::fs::{CWD, Mode, OFlags, openat};
            let fd = openat(
                CWD,
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|error| ThemeError::Io(error.into()))?;
            File::from(fd)
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            // Open the directory itself; never traverse a final reparse point.
            const OPEN_DIRECTORY: u32 = 0x02000000 | 0x00200000;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(OPEN_DIRECTORY)
                .open(path)
                .map_err(ThemeError::Io)?
        };
        if !file.metadata().map_err(ThemeError::Io)?.is_dir() {
            return Err(ThemeError::InvalidFile);
        }
        Ok(Some(Self { file }))
    }

    fn open_regular(
        &self,
        name: &str,
        write: bool,
        create: bool,
        exclusive: bool,
    ) -> Result<File, ThemeError> {
        #[cfg(not(windows))]
        let file = {
            use rustix::fs::{Mode, OFlags, openat};
            let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            flags |= if write { OFlags::RDWR } else { OFlags::RDONLY };
            if create {
                flags |= OFlags::CREATE;
            }
            if exclusive {
                flags |= OFlags::EXCL;
            }
            let fd = openat(&self.file, name, flags, Mode::from_raw_mode(0o600))
                .map_err(|error| ThemeError::Io(error.into()))?;
            File::from(fd)
        };
        #[cfg(windows)]
        let file = {
            use cap_primitives::fs::{FollowSymlinks, OpenOptions, open};
            let mut options = OpenOptions::new();
            options
                .read(true)
                .write(write)
                .create(create)
                .create_new(exclusive);
            // Public adapter in the already-pinned cap-primitives 4.0.3 API.
            options._cap_fs_ext_follow(FollowSymlinks::No);
            open(&self.file, Path::new(name), &options).map_err(ThemeError::Io)?
        };
        let metadata = file.metadata().map_err(ThemeError::Io)?;
        if !metadata.file_type().is_file() {
            return Err(ThemeError::InvalidFile);
        }
        Ok(file)
    }

    fn read_appearance_bytes(&self) -> Result<Option<Vec<u8>>, ThemeError> {
        let file = match self.open_regular(APPEARANCE_NAME, false, false, false) {
            Ok(file) => file,
            Err(ThemeError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if file.metadata().map_err(ThemeError::Io)?.len() > MAX_APPEARANCE_BYTES {
            return Err(ThemeError::SizeLimit);
        }
        let mut bytes = Vec::new();
        file.take(MAX_APPEARANCE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(ThemeError::Io)?;
        if bytes.len() as u64 > MAX_APPEARANCE_BYTES {
            return Err(ThemeError::SizeLimit);
        }
        Ok(Some(bytes))
    }

    fn read(&self, builtins: &[ThemePack]) -> Result<Registry, ThemeError> {
        let file = match self.open_regular(REGISTRY_NAME, false, false, false) {
            Ok(file) => file,
            Err(ThemeError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Registry::empty());
            }
            Err(error) => return Err(error),
        };
        if file.metadata().map_err(ThemeError::Io)?.len() > MAX_REGISTRY_BYTES as u64 {
            return Err(ThemeError::SizeLimit);
        }
        let mut bytes = Vec::new();
        file.take(MAX_REGISTRY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(ThemeError::Io)?;
        if bytes.len() > MAX_REGISTRY_BYTES {
            return Err(ThemeError::SizeLimit);
        }
        let registry: Registry = serde_json::from_slice(&bytes).map_err(ThemeError::Json)?;
        registry.validate(builtins)?;
        Ok(registry)
    }

    fn publish(&self, registry: &Registry) -> Result<(), ThemeError> {
        let bytes = serde_json::to_vec(registry).map_err(ThemeError::Json)?;
        self.publish_bytes(REGISTRY_NAME, &bytes)
    }

    fn publish_bytes(&self, target: &'static str, bytes: &[u8]) -> Result<(), ThemeError> {
        let maximum = match target {
            REGISTRY_NAME => MAX_REGISTRY_BYTES,
            APPEARANCE_NAME => MAX_APPEARANCE_BYTES as usize,
            _ => return Err(ThemeError::InvalidFile),
        };
        if bytes.len() > maximum {
            return Err(ThemeError::SizeLimit);
        }
        // Reject an unexpected current target, even though rename never follows it.
        match self.open_regular(target, false, false, false) {
            Ok(_) => {}
            Err(ThemeError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut temporary = None;
        for _ in 0..16 {
            let sequence = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
            let name = format!(".theme-packs.{}.{sequence}.tmp", std::process::id());
            match self.open_regular(&name, true, true, true) {
                Ok(file) => {
                    temporary = Some((name, file));
                    break;
                }
                Err(ThemeError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                }
                Err(error) => return Err(error),
            }
        }
        let Some((name, mut file)) = temporary else {
            return Err(ThemeError::Conflict);
        };
        let result = (|| {
            file.write_all(bytes).map_err(ThemeError::Io)?;
            file.sync_all().map_err(ThemeError::Io)?;
            drop(file);
            #[cfg(not(windows))]
            rustix::fs::renameat(&self.file, name.as_str(), &self.file, target)
                .map_err(|error| ThemeError::Io(error.into()))?;
            #[cfg(windows)]
            cap_primitives::fs::rename(&self.file, Path::new(&name), &self.file, Path::new(target))
                .map_err(ThemeError::Io)?;
            // Data is durably published on Unix. Windows does not permit syncing directories.
            #[cfg(not(windows))]
            self.file.sync_all().map_err(ThemeError::PublicationSync)?;
            Ok(())
        })();
        if result.is_err() {
            self.remove_temporary(&name);
        }
        result
    }

    fn remove_temporary(&self, name: &str) {
        #[cfg(not(windows))]
        let _ = rustix::fs::unlinkat(&self.file, name, rustix::fs::AtFlags::empty());
        #[cfg(windows)]
        let _ = cap_primitives::fs::remove_file(&self.file, Path::new(name));
    }
}

/// Cross-process registry lock shared with appearance selection writers.
///
/// Holding this guard prevents import, removal, and restoration from racing an
/// appearance save. Do not call a mutating registry operation while holding it;
/// those operations acquire the same lock internally. Read-only catalog/get are safe.
#[must_use]
pub struct RegistryLock {
    directory: Directory,
    _file: File,
}

impl RegistryLock {
    /// Atomically writes the already validated appearance JSON under this guard.
    ///
    /// The caller validates the selected package IDs while holding this same
    /// guard. Publication uses the pinned directory, even if its old path is
    /// concurrently renamed or replaced; no ambient path is reopened for writing.
    ///
    /// # Errors
    /// Rejects more than 4096 bytes, unsafe target files, or failed publication.
    /// PublicationSync means the complete new file exists but durability is uncertain.
    pub(crate) fn write_appearance(&self, bytes: &[u8]) -> Result<(), ThemeError> {
        self.directory.publish_bytes(APPEARANCE_NAME, bytes)
    }
}

/// Acquires the same writer lock used for theme registry mutations.
///
/// # Errors
/// Returns invalid-directory, special-file, symlink, lock, or I/O errors. The
/// directory and stable lock file may be created; theme data is never altered.
pub fn registry_lock(data_dir: &Path) -> Result<RegistryLock, ThemeError> {
    let Some(directory) = Directory::open(data_dir, true)? else {
        return Err(ThemeError::InvalidFile);
    };
    let file = directory.open_regular(LOCK_NAME, true, true, false)?;
    file.lock().map_err(ThemeError::Io)?;
    Ok(RegistryLock {
        directory,
        _file: file,
    })
}

fn mutate<F>(data_dir: &Path, operation: F) -> Result<(), ThemeError>
where
    F: FnOnce(&mut Registry, &[ThemePack], &Directory) -> Result<(), ThemeError>,
{
    let builtins = builtin_themes()?;
    let guard = registry_lock(data_dir)?;
    let mut registry = guard.directory.read(&builtins)?;
    operation(&mut registry, &builtins, &guard.directory)?;
    registry.validate(&builtins)?;
    guard.directory.publish(&registry)
}

/// Rejects removal of a selected slot while the registry lock is held. Theme
/// selection writers use registry_lock for the matching validation/save interval.
fn ensure_not_selected(directory: &Directory, id: &str) -> Result<(), ThemeError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Selection {
        theme: String,
        palette_light: String,
        palette_dark: String,
        #[serde(default)]
        seasonal_effect: Option<String>,
    }
    let Some(bytes) = directory.read_appearance_bytes()? else {
        return Ok(());
    };
    let selected: Selection = serde_json::from_slice(&bytes).map_err(ThemeError::Json)?;
    if !matches!(selected.theme.as_str(), "system" | "light" | "dark")
        || !valid_id(&selected.palette_light)
        || !valid_id(&selected.palette_dark)
        || selected
            .seasonal_effect
            .as_deref()
            .is_some_and(|v| !matches!(v, "auto" | "off" | "winter" | "new_year"))
    {
        return Err(ThemeError::Registry);
    }
    if selected.palette_light == id || selected.palette_dark == id {
        return Err(ThemeError::InUse);
    }
    Ok(())
}

/// Reads only `appearance.json` through the canonical bounded regular-file reader.
///
/// A missing data directory or preference file returns `None` without creating
/// directories or lock files. On Unix, opening is relative to the pinned data
/// directory and uses NOFOLLOW/NONBLOCK before checking the opened file type;
/// replacing the name with a symlink/FIFO cannot redirect or block this reader.
/// This function returns bytes only; callers validate the appearance JSON format.
///
/// # Errors
/// Rejects unsafe directories, symlinks, special files, data beyond 4096 bytes,
/// and I/O errors. The size is checked on the opened file and again after reading.
pub fn read_appearance_bytes(data_dir: &Path) -> Result<Option<Vec<u8>>, ThemeError> {
    match Directory::open(data_dir, false)? {
        Some(directory) => directory.read_appearance_bytes(),
        None => Ok(None),
    }
}

/// Returns visible bundled packages plus installed custom packages, without writing.
///
/// # Errors
/// Returns invalid builtins/registry, unsafe files, I/O errors, or size violations.
pub fn catalog(data_dir: &Path) -> Result<Vec<ThemePack>, ThemeError> {
    let mut builtins = builtin_themes()?;
    let registry = match Directory::open(data_dir, false)? {
        Some(directory) => directory.read(&builtins)?,
        None => Registry::empty(),
    };
    builtins.retain(|pack| !registry.hidden.contains(&pack.id));
    builtins.extend(registry.custom);
    Ok(builtins)
}

/// Looks up a visible package; caller-supplied IDs are never used as paths.
///
/// # Errors
/// Rejects invalid IDs and propagates catalog I/O/validation failures.
pub fn get(data_dir: &Path, id: &str) -> Result<Option<ThemePack>, ThemeError> {
    if !valid_id(id) {
        return Err(ThemeError::Identifier);
    }
    Ok(catalog(data_dir)?.into_iter().find(|pack| pack.id == id))
}

/// Checks whether a visible package exists in the requested light/dark slot.
///
/// # Errors
/// Propagates catalog I/O/validation errors instead of claiming an empty catalog.
pub fn is_known(data_dir: &Path, id: &str, mode: ThemeMode) -> Result<bool, ThemeError> {
    super::matches_mode(data_dir, id, mode)
}

fn custom_id(id: &str) -> bool {
    valid_id(id) && id.starts_with("user-") && id.len() > "user-".len()
}

/// Installs a new custom package without replacing an installed or bundled ID.
///
/// # Errors
/// Requires the reserved `user-` namespace for custom IDs. Rejects invalid input
/// before creating storage, duplicate IDs, count limits,
/// corrupt/unsafe storage, lock failures, or failed atomic publication.
pub fn import(data_dir: &Path, pack: ThemePack) -> Result<(), ThemeError> {
    pack.validate()?;
    // Reject immutable IDs without creating the data directory or lock file.
    if builtin_themes()?
        .iter()
        .any(|builtin| builtin.id == pack.id)
    {
        return Err(ThemeError::Conflict);
    }
    if !custom_id(&pack.id) {
        return Err(ThemeError::Identifier);
    }
    mutate(data_dir, |registry, _, _| {
        if registry
            .custom
            .iter()
            .any(|installed| installed.id == pack.id)
        {
            return Err(ThemeError::Conflict);
        }
        if registry.custom.len() >= MAX_CUSTOM_PACKS {
            return Err(ThemeError::SizeLimit);
        }
        registry.custom.push(pack);
        Ok(())
    })
}

/// Removes an installed custom package or hides a bundled one until restoration.
///
/// # Errors
/// Rejects invalid or absent IDs, unsafe/corrupt storage, or failed publication.
/// Selected slots and the default Lime pair cannot be removed. Appearance writers
/// must use registry_lock around their validation and atomic save.
pub fn remove(data_dir: &Path, id: &str) -> Result<(), ThemeError> {
    remove_inner(data_dir, id, None)
}

/// Removes only the exact package revision that the caller reviewed.
///
/// # Errors
/// Rejects invalid revision tokens and returns Conflict when another writer has
/// removed/reinstalled or changed that package since it was presented. Selected
/// slots, default packages, unsafe storage, and publication failures also reject.
pub fn remove_checked(
    data_dir: &Path,
    id: &str,
    expected_revision: &str,
) -> Result<(), ThemeError> {
    if expected_revision.len() != 64
        || !expected_revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ThemeError::Revision);
    }
    remove_inner(data_dir, id, Some(expected_revision))
}

fn remove_inner(data_dir: &Path, id: &str, expected: Option<&str>) -> Result<(), ThemeError> {
    if !valid_id(id) {
        return Err(ThemeError::Identifier);
    }
    if matches!(id, "kalnor-lime-light" | "kalnor-lime-dark") {
        return Err(ThemeError::InUse);
    }
    if get(data_dir, id)?.is_none() {
        return Err(ThemeError::NotFound);
    }
    mutate(data_dir, |registry, builtins, directory| {
        let current = builtins
            .iter()
            .find(|pack| pack.id == id && !registry.hidden.contains(&pack.id))
            .or_else(|| registry.custom.iter().find(|pack| pack.id == id))
            .ok_or(ThemeError::NotFound)?;
        if let Some(expected) = expected
            && super::revision(current)? != expected
        {
            return Err(ThemeError::Conflict);
        }
        ensure_not_selected(directory, id)?;
        if builtins.iter().any(|pack| pack.id == id) {
            registry.hidden.push(id.to_owned());
        } else {
            registry.custom.retain(|pack| pack.id != id);
        }
        Ok(())
    })
}

/// Makes bundled themes visible again while preserving all installed custom packages.
///
/// # Errors
/// Returns invalid/corrupt storage, locking, or atomic publication failures.
pub fn restore_builtins(data_dir: &Path) -> Result<(), ThemeError> {
    // Restoring an untouched profile must not create data or lock files.
    let builtins = builtin_themes()?;
    let Some(directory) = Directory::open(data_dir, false)? else {
        return Ok(());
    };
    if directory.read(&builtins)?.hidden.is_empty() {
        return Ok(());
    }
    mutate(data_dir, |registry, _, _| {
        registry.hidden.clear();
        Ok(())
    })
}
