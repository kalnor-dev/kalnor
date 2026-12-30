//! Canonical atomic file writing with symlink rejection, unpredictable temp
//! filenames (`create_new`), explicit Unix permissions, `fsync`, and parent
//! directory sync.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Atomically writes `data` to `path` with mode `0o600` on Unix.
///
/// # Errors
///
/// Returns an `std::io::Error` if `path` is a symlink or non-regular file, lacks
/// a parent directory or filename, random temp-name generation fails, or any
/// filesystem write/sync/rename operation fails.
pub fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    atomic_write_mode(path, data, 0o600)
}

/// Atomically creates a new file at `path` with explicit Unix permission bits
/// `mode` without overwriting an existing file.
///
/// Writes to an unpredictable temp file with `create_new(true)`, fsyncs it,
/// publishes it via `hard_link` so the first writer wins atomically, always
/// removes the temp file, and syncs the parent directory on Unix.
///
/// # Errors
///
/// Returns an `std::io::Error` with [`io::ErrorKind::AlreadyExists`] if `path`
/// already exists, [`io::ErrorKind::InvalidInput`] if `path` is a symlink or
/// non-regular file, or any filesystem/CSPRNG error.
pub fn atomic_write_new(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    reject_non_regular_target(path)?;

    let (parent, tmp) = temp_path_for(path)?;
    write_temp_file(&tmp, data, mode)?;

    if let Err(err) = reject_non_regular_target(path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let link_res = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    link_res?;

    #[cfg(unix)]
    {
        fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn temp_path_for(path: &Path) -> io::Result<(&Path, std::path::PathBuf)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent dir"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let suffix = crate::crypto::random_hex(6)?;
    let tmp = parent.join(format!(".{}.tmp.{suffix}", name.to_string_lossy()));
    Ok((parent, tmp))
}

fn write_temp_file(tmp: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let write_res = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;

        let mut file = opts.open(tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(tmp, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(tmp);
        return Err(err);
    }
    Ok(())
}

/// Atomically writes `data` to `path` with explicit Unix permission bits `mode`.
///
/// Rejects symlinks and non-regular files both before creating the temp file and
/// immediately before renaming it into place. Removes the temp file on any error.
///
/// # Errors
///
/// Returns an `std::io::Error` if `path` is a symlink or non-regular file, lacks
/// a parent directory or filename, random temp-name generation fails, or any
/// filesystem write/sync/rename operation fails.
pub fn atomic_write_mode(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    reject_non_regular_target(path)?;

    let (parent, tmp) = temp_path_for(path)?;
    write_temp_file(&tmp, data, mode)?;

    if let Err(err) = reject_non_regular_target(path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    #[cfg(unix)]
    {
        fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn reject_non_regular_target(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target is a symlink or not a regular file",
            ))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_overwrites_empty_and_unicode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("notiz-äöü.txt");

        atomic_write(&target, b"hello").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"hello");

        atomic_write(&target, "ümläut-🔑".as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "ümläut-🔑");

        atomic_write(&target, b"").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"");
    }

    #[cfg(unix)]
    #[test]
    fn enforces_exact_modes_and_rejects_symlink() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.env");
        atomic_write(&secret, b"K=V\n").unwrap();
        let mode = fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let public = dir.path().join("note.md");
        atomic_write_mode(&public, b"hi", 0o644).unwrap();
        let pub_mode = fs::metadata(&public).unwrap().permissions().mode() & 0o777;
        assert_eq!(pub_mode, 0o644);

        let real = dir.path().join("real.txt");
        let link = dir.path().join("link.txt");
        fs::write(&real, b"untouched").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = atomic_write(&link, b"overwrite").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&real).unwrap(), b"untouched");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let temps = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(temps, 0);
    }

    #[test]
    fn rejects_directory_and_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let err = atomic_write(dir.path(), b"x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let missing = dir.path().join("no-such-dir").join("file.txt");
        assert!(atomic_write(&missing, b"x").is_err());
    }

    #[test]
    fn atomic_write_new_is_exclusive_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("decision.json");
        atomic_write_new(&target, b"first", 0o600).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");

        let err = atomic_write_new(&target, b"second", 0o600).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), b"first");

        #[cfg(unix)]
        {
            let real = dir.path().join("real.json");
            let link = dir.path().join("link.json");
            fs::write(&real, b"keep").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let err = atomic_write_new(&link, b"bad", 0o600).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read(&real).unwrap(), b"keep");
        }

        let temps = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(temps, 0);
    }
}
