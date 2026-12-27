//! bwrap-Huelle fuer `llama-server`: Modell lesend, GPU-Geraete, leeres HOME,
//! keine Umgebungsvariablen mit Schluesseln, kein Datenordner, keine Projekte.
//!
//! Das Netz des Hosts bleibt geteilt (der Server bindet 127.0.0.1); das ist ein
//! dokumentiertes Restrisiko. `/sys` ist lesend sichtbar, weil CUDA die GPUs
//! darueber aufzaehlt; dort liegen Hardware-Angaben, keine Nutzerdaten.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kalnor_sandbox::{SECCOMP_FD, SeccompDatei, SeccompFehler};

/// Einzig zulaessige Huelle.
pub const BWRAP: &str = "/usr/bin/bwrap";
/// HOME in der Huelle (leeres tmpfs).
const HOME: &str = "/home/llama";
const ETC_AUSWAHL: [&str; 8] = [
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "passwd",
    "group",
    "nsswitch.conf",
    "localtime",
    "os-release",
];

/// GPU-Geraete des Hosts: `/dev/nvidia*`, `/dev/dri`, `/dev/kfd`.
#[must_use]
pub fn gpu_geraete() -> Vec<PathBuf> {
    let mut liste = Vec::new();
    if let Ok(eintraege) = std::fs::read_dir("/dev") {
        for e in eintraege.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("nvidia") {
                liste.push(e.path());
            }
        }
    }
    for fest in ["/dev/dri", "/dev/kfd"] {
        if Path::new(fest).exists() {
            liste.push(PathBuf::from(fest));
        }
    }
    liste.sort();
    liste
}

/// Lesende Pfade fuer GPU-Programme (CUDA-Bibliotheken, `/sys` fuer NVML und CUDA): gemeinsame
/// Quelle fuer die Huelle der Server und die Sonden (`llama-server --help`, `nvidia-smi`).
#[must_use]
pub fn gpu_lesepfade() -> Vec<PathBuf> {
    ["/opt/cuda", "/sys"]
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect()
}

fn mount(a: &mut Vec<OsString>, flag: &str, quelle: &Path, ziel: &Path) {
    a.push(flag.into());
    a.push(quelle.into());
    a.push(ziel.into());
}

fn tmpfs(a: &mut Vec<OsString>, groesse: u64, pfad: &str) {
    a.push("--size".into());
    a.push(groesse.to_string().into());
    a.push("--tmpfs".into());
    a.push(pfad.into());
}

/// Baut die `bwrap`-Argumente bis einschliesslich des Zielprogramms und seiner Argumente.
/// `lesen`: Dateien, die nur lesend sichtbar sind (Modelle, ggf. das Programm selbst).
#[must_use]
pub fn bwrap_argumente(
    programm: &Path,
    lesen: &[PathBuf],
    geraete: &[PathBuf],
    gpu: u32,
    argv: &[OsString],
) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "--die-with-parent",
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--share-net",
        "--new-session",
        "--clearenv",
    ]
    .map(OsString::from)
    .to_vec();
    a.push("--seccomp".into());
    a.push(SECCOMP_FD.to_string().into());
    mount(&mut a, "--ro-bind", Path::new("/usr"), Path::new("/usr"));
    for name in ["bin", "lib", "lib64", "sbin"] {
        let host = PathBuf::from(format!("/{name}"));
        match std::fs::symlink_metadata(&host) {
            Ok(m) if m.file_type().is_symlink() => {
                let ziel = std::fs::read_link(&host)
                    .unwrap_or_else(|_| PathBuf::from(format!("usr/{name}")));
                a.push("--symlink".into());
                a.push(ziel.into());
                a.push(host.into());
            }
            Ok(_) => mount(&mut a, "--ro-bind", &host, &host),
            Err(_) => {}
        }
    }
    for name in ETC_AUSWAHL {
        let host = Path::new("/etc").join(name);
        if std::fs::symlink_metadata(&host).is_ok() {
            mount(&mut a, "--ro-bind", &host, &host);
        }
    }
    for p in gpu_lesepfade() {
        mount(&mut a, "--ro-bind", &p, &p);
    }
    a.extend(["--proc", "/proc", "--dev", "/dev"].map(OsString::from));
    for g in geraete {
        mount(&mut a, "--dev-bind", g, g);
    }
    tmpfs(&mut a, 256 * 1024 * 1024, "/dev/shm");
    tmpfs(&mut a, 1024 * 1024 * 1024, "/tmp");
    tmpfs(&mut a, 256 * 1024 * 1024, HOME);
    for p in lesen {
        mount(&mut a, "--ro-bind", p, p);
    }
    for (name, wert) in [
        ("PATH", "/usr/bin"),
        ("HOME", HOME),
        ("LANG", "C"),
        ("CUDA_VISIBLE_DEVICES", &gpu.to_string()),
    ] {
        a.push("--setenv".into());
        a.push(name.into());
        a.push(wert.into());
    }
    a.push("--chdir".into());
    a.push("/tmp".into());
    a.push("--".into());
    a.push(programm.into());
    a.extend(argv.iter().cloned());
    a
}

/// Bereitet den Seccomp-BPF-Filter fuer die `llama-server`-Huelle vor (`--seccomp 3`) und
/// liefert die Datei-Wache samt Starter-Programm und Argumentliste fuer `bwrap`.
///
/// # Errors
///
/// Liefert [`SeccompFehler`], wenn das BPF-Programm auf dieser Architektur oder im
/// Zielverzeichnis nicht angelegt werden kann.
pub fn bwrap_seccomp_vorbereiten(
    verzeichnis: &Path,
    kennung: &str,
    bwrap_argv: &[OsString],
) -> Result<(SeccompDatei, PathBuf, Vec<OsString>), SeccompFehler> {
    let seccomp = SeccompDatei::anlegen(verzeichnis, kennung)?;
    let (starter, starter_argv) = seccomp.aufruf(Path::new(BWRAP), bwrap_argv);
    Ok((seccomp, starter, starter_argv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huelle_enthaelt_nur_das_noetige() {
        let a: Vec<String> = bwrap_argumente(
            Path::new("/usr/bin/llama-server"),
            &[PathBuf::from("/var/lib/ollama/blobs/sha256-x")],
            &[PathBuf::from("/dev/nvidia0")],
            0,
            &["-m".into(), "/var/lib/ollama/blobs/sha256-x".into()],
        )
        .iter()
        .map(|x| x.to_string_lossy().into_owned())
        .collect();
        let text = a.join(" ");
        assert!(text.contains("--clearenv") && text.contains("--unshare-all"));
        assert!(text.contains("--unshare-user") && text.contains("--disable-userns"));
        assert!(text.contains("--seccomp 3"));
        assert!(
            text.contains(
                "--ro-bind /var/lib/ollama/blobs/sha256-x /var/lib/ollama/blobs/sha256-x"
            )
        );
        assert!(text.contains("--dev-bind /dev/nvidia0 /dev/nvidia0"));
        assert!(text.contains("--tmpfs /home/llama"));
        assert!(text.contains("--setenv HOME /home/llama"));
        assert!(
            !text.contains("--bind "),
            "keine schreibbaren Binds: {text}"
        );
        let trenner = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[trenner + 1], "/usr/bin/llama-server");
    }
}
