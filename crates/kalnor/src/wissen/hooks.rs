//! Portable POSIX `sh` pre-commit hook installer and CI workflow templates.
//!
//! Never overwrites an unmanaged `.git/hooks/pre-commit` unless `--force` is
//! explicitly specified. Rejects symlinks on `.git`, `hooks`, and `pre-commit`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Quellen, quellen_laden};

/// Marker embedded in every hook managed by Kalnor.
pub const MANAGED_MARKER: &str = "# kalnor-managed-hook";

const HOOK_SCRIPT: &str = "\
#!/bin/sh
# kalnor-managed-hook
# Portable POSIX sh pre-commit hook installed by `kalnor knowledge install-hook`.
set -eu

if ! command -v kalnor >/dev/null 2>&1; then
  printf 'kalnor pre-commit hook: `kalnor` binary not found in PATH.\\n' >&2
  exit 1
fi

exec kalnor knowledge check
";

const CI_GITHUB_TEMPLATE: &str = "\
name: Knowledge Check

on:
  push:
    branches: [main]
  pull_request:

permissions:
  contents: read

jobs:
  knowledge-check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install Kalnor
        run: cargo install --git https://github.com/kalnor-dev/kalnor.git --bin kalnor --locked
      - name: Validate knowledge base
        run: |
          mkdir -p \"$HOME/.config/kalnor\"
          cat > \"$HOME/.config/kalnor/sources.json\" <<EOF
          {
            \"version\": 1,
            \"legacy\": true,
            \"sources\": {
              \"private\": {\"root\": \"$GITHUB_WORKSPACE\", \"read\": true, \"write\": false},
              \"work\": {\"root\": \"$GITHUB_WORKSPACE\", \"read\": true, \"write\": false},
              \"public\": {\"root\": \"$GITHUB_WORKSPACE\", \"read\": true, \"write\": false}
            }
          }
          EOF
          kalnor knowledge check
";

const CI_GITEA_TEMPLATE: &str = "\
name: Knowledge Check

on:
  push:
    branches: [main]
  pull_request:

jobs:
  knowledge-check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install Kalnor
        run: cargo install --git https://github.com/kalnor-dev/kalnor.git --bin kalnor --locked
      - name: Validate knowledge base
        run: |
          mkdir -p \"$HOME/.config/kalnor\"
          cat > \"$HOME/.config/kalnor/sources.json\" <<EOF
          {
            \"version\": 1,
            \"legacy\": true,
            \"sources\": {
              \"private\": {\"root\": \"$PWD\", \"read\": true, \"write\": false},
              \"work\": {\"root\": \"$PWD\", \"read\": true, \"write\": false},
              \"public\": {\"root\": \"$PWD\", \"read\": true, \"write\": false}
            }
          }
          EOF
          kalnor knowledge check
";

/// Outcome reported by [`install_pre_commit_hook`].
#[derive(Debug, Serialize)]
pub struct HookInstallResult {
    /// Repository root directory.
    pub repo: PathBuf,
    /// Installed hook path.
    pub hook_path: PathBuf,
    /// Whether an existing hook was updated/replaced (`updated`, `replaced`, or `installed`).
    pub action: &'static str,
}

/// Return the CI workflow template for `provider` (`github` or `gitea`).
///
/// # Errors
///
/// Returns `Err` when `provider` is not a supported CI provider name.
pub fn ci_template(provider: &str) -> Result<&'static str, String> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "github" => Ok(CI_GITHUB_TEMPLATE),
        "gitea" => Ok(CI_GITEA_TEMPLATE),
        other => Err(format!(
            "Unsupported CI provider '{other}' (expected 'github' or 'gitea')"
        )),
    }
}

/// Return the exact POSIX `sh` pre-commit hook script written by Kalnor.
#[must_use]
pub fn hook_script() -> &'static str {
    HOOK_SCRIPT
}

/// Resolve the target repository root for hook installation.
///
/// When `explicit` is `None`, selects the single unique writable root from
/// `sources.json`. Fails cleanly when zero or multiple writable roots exist.
///
/// # Errors
///
/// Returns `Err` if the repository path is missing, ambiguous, or not a directory.
pub fn resolve_repo_root(
    explicit: Option<&Path>,
    quellen: Option<&Quellen>,
) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if !path.is_dir() {
            return Err(format!(
                "Repository path is not a directory: {}",
                path.display()
            ));
        }
        return Ok(path.to_path_buf());
    }
    let loaded;
    let q = match quellen {
        Some(q) => q,
        None => {
            loaded = quellen_laden()?;
            &loaded
        }
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in q.write_roots.values() {
        if !roots.iter().any(|existing| existing == root) {
            roots.push(root.clone());
        }
    }
    match roots.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(
            "No writable knowledge repository found in sources.json; pass --repo <PATH>".to_owned(),
        ),
        _ => Err(
            "Multiple writable knowledge roots found in sources.json; pass --repo <PATH>"
                .to_owned(),
        ),
    }
}

/// Resolve the `.git` directory for a repository (supporting `.git` files with `gitdir:`).
fn resolve_git_dir(repo: &Path) -> Result<PathBuf, String> {
    let dot_git = repo.join(".git");
    let meta = fs::symlink_metadata(&dot_git)
        .map_err(|_| format!("Not a git repository (missing .git): {}", repo.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing symlinked .git path: {}",
            dot_git.display()
        ));
    }
    if meta.is_dir() {
        return Ok(dot_git);
    }
    if meta.is_file() {
        let raw = fs::read_to_string(&dot_git)
            .map_err(|e| format!("Failed to read {}: {e}", dot_git.display()))?;
        let Some(target) = raw
            .lines()
            .next()
            .and_then(|l| l.trim().strip_prefix("gitdir:"))
            .map(str::trim)
        else {
            return Err(format!("Invalid .git pointer file: {}", dot_git.display()));
        };
        let resolved = {
            let p = Path::new(target);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                repo.join(p)
            }
        };
        let gmeta = fs::symlink_metadata(&resolved)
            .map_err(|_| format!("gitdir target missing: {}", resolved.display()))?;
        if gmeta.file_type().is_symlink() || !gmeta.is_dir() {
            return Err(format!(
                "gitdir target is not a regular directory: {}",
                resolved.display()
            ));
        }
        return Ok(resolved);
    }
    Err(format!("Invalid .git entry: {}", dot_git.display()))
}

/// Install the portable POSIX `sh` `pre-commit` hook in `repo`.
///
/// Refuses to overwrite an existing unmanaged hook unless `force` is `true`.
///
/// # Errors
///
/// Returns `Err` if `.git` is missing or symlinked, an unmanaged hook already
/// exists without `force`, or the hook file cannot be written atomically.
pub fn install_pre_commit_hook(repo: &Path, force: bool) -> Result<HookInstallResult, String> {
    let git_dir = resolve_git_dir(repo)?;
    let hooks_dir = git_dir.join("hooks");
    if let Ok(meta) = fs::symlink_metadata(&hooks_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "Refusing symlinked or non-directory hooks path: {}",
                hooks_dir.display()
            ));
        }
    } else {
        fs::create_dir_all(&hooks_dir)
            .map_err(|e| format!("Failed to create {}: {e}", hooks_dir.display()))?;
    }

    let hook_path = hooks_dir.join("pre-commit");
    let action = match fs::symlink_metadata(&hook_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing symlinked pre-commit hook: {}",
                    hook_path.display()
                ));
            }
            if !meta.is_file() {
                return Err(format!(
                    "Existing pre-commit path is not a regular file: {}",
                    hook_path.display()
                ));
            }
            let existing = fs::read_to_string(&hook_path).map_err(|e| {
                format!("Failed to read existing hook {}: {e}", hook_path.display())
            })?;
            if existing.contains(MANAGED_MARKER) {
                "updated"
            } else if force {
                "replaced"
            } else {
                return Err(format!(
                    "Refusing to overwrite existing unmanaged pre-commit hook at {}. \
                     Add your own call to `kalnor knowledge check`, or pass --force.",
                    hook_path.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "installed",
        Err(e) => {
            return Err(format!(
                "Failed to inspect hook path {}: {e}",
                hook_path.display()
            ));
        }
    };

    kalnor_security::fs_atomic::atomic_write_mode(&hook_path, HOOK_SCRIPT.as_bytes(), 0o755)
        .map_err(|e| {
            format!(
                "Failed to write pre-commit hook {}: {e}",
                hook_path.display()
            )
        })?;

    Ok(HookInstallResult {
        repo: repo.to_path_buf(),
        hook_path,
        action,
    })
}
