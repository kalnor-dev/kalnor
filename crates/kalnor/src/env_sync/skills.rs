//! `kalnor env skills`: verlinkt eigene und gepruefte Skills in die Agenten-Ordner.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::fehler::Fehler;

use super::{finde_env_dir, home_dir, mit_tilde};

const QUELLEN: [&str; 2] = ["skills-extern", "skills"];
const NUR_CLAUDE: &str = "skills-claude";
const ZIELE: [&str; 4] = [
    ".claude/skills",
    ".codex/skills",
    ".kimi-code/skills",
    ".gemini/config/skills",
];

fn link_dir(source: &Path, dest: &Path) -> &'static str {
    let meta = fs::symlink_metadata(dest);
    if let Ok(m) = meta {
        if m.file_type().is_symlink() {
            if let Ok(cur) = fs::read_link(dest)
                && cur == source
            {
                return "aktuell";
            }
            if let (Ok(r_dest), Ok(r_src)) = (fs::canonicalize(dest), fs::canonicalize(source))
                && r_dest == r_src
            {
                return "aktuell";
            }
            if fs::remove_file(dest).is_err() {
                return "nicht ersetzbar";
            }
        } else if m.is_dir() {
            return "uebersprungen (echtes Verzeichnis)";
        } else {
            return "uebersprungen";
        }
    }
    match std::os::unix::fs::symlink(source, dest) {
        Ok(()) => "neu",
        Err(_) => "Link fehlgeschlagen",
    }
}

fn unter_wurzel(pfad: &Path, wurzeln: &[PathBuf]) -> bool {
    let resolved = fs::canonicalize(pfad).unwrap_or_else(|_| pfad.to_path_buf());
    for w in wurzeln {
        let w_real = fs::canonicalize(w).unwrap_or_else(|_| w.clone());
        if resolved.starts_with(&w_real) || pfad.starts_with(w) {
            return true;
        }
    }
    false
}

fn prune(target: &Path, wurzeln: &[PathBuf], valid: &BTreeSet<String>) -> usize {
    let Ok(entries) = fs::read_dir(target) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if valid.contains(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let Ok(link) = fs::read_link(&p) else {
            continue;
        };
        let points_to = if link.is_absolute() {
            link
        } else {
            target.join(link)
        };
        if !unter_wurzel(&points_to, wurzeln) {
            continue;
        }
        if fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn sammle_skills(dir: &Path, ziel: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut pfade: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    pfade.sort();
    for p in pfade {
        if p.is_dir()
            && p.join("SKILL.md").is_file()
            && let Some(name) = p.file_name().and_then(|s| s.to_str())
        {
            ziel.insert(name.to_owned(), p);
        }
    }
}

/// Ergebnis eines `kalnor env skills`-Laufs.
#[derive(Debug, Default)]
pub struct SkillsErgebnis {
    /// Anzahl der gemeinsam fuer alle Agenten verlinkten Skills.
    pub shared: usize,
    /// Anzahl der ausschliesslich fuer Claude verlinkten Skills.
    pub only_claude: usize,
    /// Anzahl der neu angelegten Symlinks.
    pub created: usize,
    /// Anzahl der entfernten veralteten Symlinks.
    pub pruned: usize,
    /// Hinweise zu uebersprungenen Zielen oder fehlgeschlagenen Links.
    pub notes: Vec<String>,
}

/// Verlinkt alle Skills unter `env_dir` in die vorhandenen Agenten-Verzeichnisse unter `home`.
pub fn verlinken_in(env_dir: &Path, home: &Path) -> SkillsErgebnis {
    let mut erg = SkillsErgebnis::default();
    let mut source_roots: Vec<PathBuf> = QUELLEN.iter().map(|s| env_dir.join(s)).collect();
    let claude_root = env_dir.join(NUR_CLAUDE);

    // Auch alte ai/skills*-Wurzeln beim Pruning beruecksichtigen, falls Links migrieren.
    if let Some(repo) = env_dir.parent() {
        for q in QUELLEN {
            let alt = repo.join("ai").join(q);
            if alt != env_dir.join(q) {
                source_roots.push(alt);
            }
        }
        let alt_c = repo.join("ai").join(NUR_CLAUDE);
        if alt_c != claude_root {
            source_roots.push(alt_c);
        }
    }

    let mut nach_name = BTreeMap::new();
    for s in QUELLEN {
        sammle_skills(&env_dir.join(s), &mut nach_name);
    }
    let mut nur_claude = BTreeMap::new();
    sammle_skills(&claude_root, &mut nur_claude);

    if nach_name.is_empty() && nur_claude.is_empty() {
        erg.notes
            .push("Skills: keine Quellordner mit Skills gefunden".to_owned());
        return erg;
    }

    let names: BTreeSet<String> = nach_name.keys().cloned().collect();
    erg.shared = nach_name.len();
    erg.only_claude = nur_claude.len();

    let mut prune_roots = source_roots.clone();
    prune_roots.push(claude_root);

    let claude_target = home.join(ZIELE[0]);
    for rel in ZIELE {
        let target = home.join(rel);
        let Some(parent) = target.parent() else {
            continue;
        };
        if !parent.is_dir() {
            erg.notes.push(format!(
                "Uebersprungen: {} existiert nicht",
                mit_tilde(parent, home)
            ));
            continue;
        }
        if let Err(e) = fs::create_dir_all(&target) {
            erg.notes
                .push(format!("Hinweis: {}: {e}", mit_tilde(&target, home)));
            continue;
        }
        let ist_claude = target == claude_target;
        let mut valid = names.clone();
        for (name, src) in &nach_name {
            match link_dir(src, &target.join(name)) {
                "neu" => erg.created += 1,
                "aktuell" => {}
                msg => erg
                    .notes
                    .push(format!("Hinweis: {msg}: {}", target.join(name).display())),
            }
        }
        if ist_claude {
            for (name, src) in &nur_claude {
                if names.contains(name) {
                    continue;
                }
                valid.insert(name.clone());
                match link_dir(src, &target.join(name)) {
                    "neu" => erg.created += 1,
                    "aktuell" => {}
                    msg => erg
                        .notes
                        .push(format!("Hinweis: {msg}: {}", target.join(name).display())),
                }
            }
        }
        erg.pruned += prune(&target, &prune_roots, &valid);
    }
    erg
}

/// CLI-Einstieg fuer `kalnor env skills`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn das Home-Verzeichnis oder das `env`-Verzeichnis nicht bestimmt
/// werden kann.
pub fn ausfuehren(env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let erg = verlinken_in(&env_dir, &home);
    println!(
        "Skills:  {} verlinkt (+{} nur Claude) ({} neu, {} bereinigt) -> ~/.claude/skills, ~/.codex/skills, ~/.kimi-code/skills, ~/.gemini/config/skills",
        erg.shared, erg.only_claude, erg.created, erg.pruned
    );
    for note in &erg.notes {
        eprintln!("  {note}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prioritaet_claude_only_und_pruning() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let env_dir = t.path().join("repo/env");
        fs::create_dir_all(env_dir.join("skills-extern/doppelt")).unwrap();
        fs::create_dir_all(env_dir.join("skills/doppelt")).unwrap();
        fs::create_dir_all(env_dir.join("skills-claude/nur-claude")).unwrap();
        fs::write(env_dir.join("skills-extern/doppelt/SKILL.md"), "ext").unwrap();
        fs::write(env_dir.join("skills/doppelt/SKILL.md"), "own").unwrap();
        fs::write(env_dir.join("skills-claude/nur-claude/SKILL.md"), "cc").unwrap();

        fs::create_dir_all(home.join(".claude/skills")).unwrap();
        fs::create_dir_all(home.join(".codex/skills")).unwrap();
        std::os::unix::fs::symlink(
            env_dir.join("skills/veraltet"),
            home.join(".claude/skills/veraltet"),
        )
        .unwrap();
        fs::create_dir_all(home.join(".claude/skills/fremd-ordner")).unwrap();

        let erg = verlinken_in(&env_dir, &home);
        assert_eq!(erg.shared, 1);
        assert_eq!(erg.only_claude, 1);
        assert_eq!(erg.pruned, 1);
        assert_eq!(
            fs::read_link(home.join(".codex/skills/doppelt")).unwrap(),
            env_dir.join("skills/doppelt")
        );
        assert!(home.join(".claude/skills/nur-claude").exists());
        assert!(!home.join(".codex/skills/nur-claude").exists());
        assert!(home.join(".claude/skills/fremd-ordner").is_dir());
    }
}
