//! Optionales, frei konfigurierbares Multi-Maschinen-Usage-Tracking.
//!
//! Grundsatz:
//! - 100 % optional: Ohne `usage_sync` in `sources.json` arbeitet Kalnor rein lokal.
//! - Konfliktfrei: Jede Maschine schreibt nur in `<path>/<machine_id>/<YYYY-MM>.jsonl`.
//! - Datenschutz: Gespeichert werden ausschliesslich Tages-/Modell-Summen (keine Prompts,
//!   keine Dateipfade, keine Geheimnisse).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{Payload, Wert};
use serde::{Deserialize, Serialize};

use crate::backend::Backend;
use crate::befehle::billing_modus;
use crate::extern_verbrauch::ExternIndex;
use crate::konfig;
use crate::verbrauch_archiv::{Archiv, ArchivZeile, backend_von, lokaler_host};

const MAX_SYNC_DATEI_BYTES: u64 = 64 << 20;
const MAX_SYNC_ZEILEN: usize = 1_000_000;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_STDOUT_MAX: u64 = 4 * 1024 * 1024;
const GIT_STDERR_MAX: u64 = 64 * 1024;

/// Optionale Konfiguration fuer `usage_sync` in `sources.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSyncKonfig {
    /// Lokaler Verzeichnis- oder Git-Repo-Pfad für den Verbrauchsaustausch.
    pub pfad: PathBuf,
    /// Stabile Kennung dieser Maschine.
    pub machine_id: String,
    /// Ob vor/nach dem Sync automatisch `git pull`/`git push` ausgeführt wird.
    pub git_sync: bool,
}

/// Eine einzelne konfliktfreie JSONL-Zeile je (Maschine, Tag, Backend, Modell).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageSyncZeile {
    /// Formatversion der JSONL-Zeile.
    pub v: u8,
    /// Kennung der erzeugenden Maschine.
    pub machine: String,
    /// UTC-Tag (`YYYY-MM-DD`).
    pub day: String,
    /// Backend-Name.
    pub backend: String,
    /// Modellname.
    pub model: String,
    /// Nicht gecachte Eingabetokens.
    pub inp: u64,
    /// Aus dem Cache gelesene Tokens.
    pub cr: u64,
    /// In den Cache geschriebene Tokens.
    pub cw: u64,
    /// Ausgabetokens.
    pub out: u64,
    /// Anzahl der zusammengefassten Anfragen.
    pub requests: u64,
}

/// Zusammenfassung eines `usage sync`-Laufs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncBericht {
    /// Kennung der lokalen Maschine.
    pub machine: String,
    /// Verwendeter Sync-Ordnerpfad.
    pub path: String,
    /// Anzahl exportierter Tageszeilen.
    pub exported_rows: usize,
    /// Anzahl geschriebener JSONL-Dateien.
    pub exported_files: usize,
    /// Importierte fremde Maschinenkennungen.
    pub imported_machines: Vec<String>,
    /// Gesamtzahl importierter Zeilen.
    pub imported_rows: u64,
    /// Ob vorher ein `git pull` ausgeführt wurde.
    pub git_pulled: bool,
    /// Ob anschließend ein `git push` ausgeführt wurde.
    pub git_pushed: bool,
}

/// Zusammenfassung eines `usage import-ledger`-Laufs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerImportBericht {
    /// Ziel-Maschinenkennung im Archiv.
    pub machine: String,
    /// Anzahl gespeicherter Tageszeilen.
    pub stored_rows: u64,
    /// Summe der importierten Anfragen.
    pub requests: u64,
    /// Frühester enthaltener UTC-Tag.
    pub from: String,
    /// Spätester enthaltener UTC-Tag.
    pub to: String,
}

/// Prueft, ob eine `machine_id` als Ordnername sicher und gueltig ist (`[a-zA-Z0-9._-]`, 1..=64).
#[must_use]
pub fn maschine_gueltig(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn host_bereinigt() -> String {
    let roh = lokaler_host().unwrap_or_else(|| "local".to_owned());
    let bereinigt: String = roh
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if maschine_gueltig(&bereinigt) {
        bereinigt
    } else {
        "local".to_owned()
    }
}

/// Liefert die konfigurierte `machine_id` (aus `sources.json`) oder den Hostnamen.
#[must_use]
pub fn aktuelle_maschine() -> String {
    konfig_laden()
        .ok()
        .flatten()
        .map(|k| k.machine_id)
        .unwrap_or_else(host_bereinigt)
}

fn expandiere_pfad(roh: &str) -> PathBuf {
    if let Some(rest) = roh.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(roh)
}

/// Laedt den optionalen `usage_sync`-Block aus `KALNOR_CONFIG/sources.json`
/// bzw. `~/.config/kalnor/sources.json`. Fehlt die Datei oder `usage_sync`, gibt es `Ok(None)`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `sources.json` unlesbar, ungültiges JSON oder der
/// `usage_sync`-Block fehlerhaft konfiguriert ist.
pub fn konfig_laden() -> Result<Option<UsageSyncKonfig>, String> {
    let konfig_dir = konfig::konfig_verzeichnis();
    konfig_laden_aus(konfig_dir.as_deref())
}

pub(crate) fn konfig_laden_aus(
    konfig_dir: Option<&Path>,
) -> Result<Option<UsageSyncKonfig>, String> {
    let Some(pfad) = konfig_dir.map(|d| d.join("sources.json")) else {
        return Ok(None);
    };
    let text = match fs::read_to_string(&pfad) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("sources.json unreadable: {e}")),
    };
    let wert: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("sources.json invalid: {e}"))?;
    let Some(sync) = wert.get("usage_sync") else {
        return Ok(None);
    };
    if sync.is_null() {
        return Ok(None);
    }
    let obj = sync
        .as_object()
        .ok_or_else(|| "sources.json: usage_sync must be an object".to_owned())?;
    let roh_pfad = obj
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if roh_pfad.is_empty() {
        return Ok(None);
    }
    let machine_id = match obj
        .get("machine_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(m) => {
            if !maschine_gueltig(m) {
                return Err(format!(
                    "sources.json: usage_sync.machine_id '{m}' contains invalid characters"
                ));
            }
            m.to_owned()
        }
        None => host_bereinigt(),
    };
    let git_sync = obj
        .get("git_sync")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok(Some(UsageSyncKonfig {
        pfad: expandiere_pfad(roh_pfad),
        machine_id,
        git_sync,
    }))
}

fn tag_aus_ts(ts: &str) -> Option<String> {
    let datum = ts.get(..10)?;
    let b = datum.as_bytes();
    if b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        Some(datum.to_owned())
    } else {
        None
    }
}

/// Liest alle `Usage`-Anfragen eines Ledgers als Tageszeilen je `(Tag, Backend, Modell)`
/// plus alle darin vorkommenden `session_id`s (fuer die Entdoppelung gegen `extern-usage`).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn das Ledger nicht geöffnet oder Ereignisse nicht
/// gelesen werden können.
pub fn sammle_ledger_tageszeilen(
    ledger_pfad: &Path,
    preise: &PreisTabelle,
) -> Result<(Vec<ArchivZeile>, HashSet<String>), String> {
    let ledger = match SqliteLedger::oeffnen_nur_lesen(ledger_pfad) {
        Ok(l) => l,
        Err(kalnor_ledger::LedgerFehler::Fehlt { .. }) => {
            return Ok((Vec::new(), HashSet::new()));
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut sitzungen = HashSet::new();
    let mut karte: BTreeMap<(String, &'static str, String), ArchivZeile> = BTreeMap::new();

    for run_id in ledger.lauf_ids().map_err(|e| e.to_string())? {
        let ereignisse = ledger.ereignisse(&run_id).map_err(|e| e.to_string())?;
        if ereignisse.is_empty() {
            continue;
        }
        let mut usage_tage_liste: Vec<String> = Vec::new();
        let fallback_tag = ereignisse
            .first()
            .and_then(|e| tag_aus_ts(&e.ts))
            .unwrap_or_else(|| "1970-01-01".to_owned());
        for e in &ereignisse {
            match &e.payload {
                Payload::RunStarted(gestartet) => {
                    if let Wert::Bekannt(s) = &gestartet.session_id {
                        sitzungen.insert(s.clone());
                    }
                }
                Payload::Usage(_) => {
                    usage_tage_liste
                        .push(tag_aus_ts(&e.ts).unwrap_or_else(|| fallback_tag.clone()));
                }
                _ => {}
            }
        }
        let projektion = projiziere(
            &ereignisse,
            Quelle::Live,
            billing_modus(&ereignisse),
            preise,
            &BillingEingaben::default(),
        );
        for (idx, req) in projektion.requests.iter().enumerate() {
            let day = usage_tage_liste
                .get(idx)
                .cloned()
                .unwrap_or_else(|| fallback_tag.clone());
            let agent = backend_von(Backend::name_normalisiert(&req.provider));
            let model = req
                .model_served
                .bekannt()
                .or_else(|| req.model_requested.bekannt())
                .cloned()
                .unwrap_or_else(|| "unknown".to_owned());
            let ziel = karte
                .entry((day.clone(), agent, model.clone()))
                .or_insert(ArchivZeile {
                    agent,
                    day,
                    model,
                    inp: 0,
                    cr: 0,
                    cw: 0,
                    out: 0,
                    requests: 0,
                });
            ziel.requests = ziel.requests.saturating_add(1);
            ziel.inp = ziel
                .inp
                .saturating_add(req.tokens_input_uncached.bekannt().copied().unwrap_or(0));
            ziel.cr = ziel
                .cr
                .saturating_add(req.tokens_cache_read.bekannt().copied().unwrap_or(0));
            ziel.cw = ziel
                .cw
                .saturating_add(req.tokens_cache_write.bekannt().copied().unwrap_or(0));
            ziel.out = ziel
                .out
                .saturating_add(req.tokens_output.bekannt().copied().unwrap_or(0));
        }
    }

    Ok((karte.into_values().collect(), sitzungen))
}

/// Uebernimmt die historischen `Usage`-Anfragen eines (Backup-)Ledgers direkt als
/// Archiv-Maschine in `extern-usage.sqlite`, damit Altwerte auch nach einem Reset
/// vollstaendig im Bericht erscheinen.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `machine_id` ungültig ist, das Ledger fehlt oder
/// Lesen bzw. Speichern im Archiv fehlschlägt.
pub fn import_ledger_in_archiv(
    index_pfad: &Path,
    ledger_pfad: &Path,
    machine_id: &str,
    preise: &PreisTabelle,
) -> Result<LedgerImportBericht, String> {
    if !maschine_gueltig(machine_id) {
        return Err(format!("Invalid machine name: {machine_id}"));
    }
    if !ledger_pfad.is_file() {
        return Err(format!("Ledger file not found: {}", ledger_pfad.display()));
    }
    let (rows, _) = sammle_ledger_tageszeilen(ledger_pfad, preise)?;
    let requests: u64 = rows.iter().map(|r| r.requests).sum();
    let archiv = Archiv {
        machine: machine_id.to_owned(),
        // Leerer Host stellt sicher, dass archivierte Ledger-Altwerte nicht durch
        // aktive Live-Tage derselben Maschine ausgeblendet werden (keine Doppelzaehlung,
        // da diese Laeufe nicht mehr im aktiven Ledger liegen).
        host: String::new(),
        source_rows: rows.len() as u64,
        rows,
    };
    let ergebnis = ExternIndex::oeffnen(index_pfad)?.archiv_ersetzen(&archiv)?;
    Ok(LedgerImportBericht {
        machine: ergebnis.machine,
        stored_rows: ergebnis.stored_rows,
        requests,
        from: ergebnis.from,
        to: ergebnis.to,
    })
}

fn schreibe_datei_atomar(ziel: &Path, inhalt: &[u8]) -> Result<(), String> {
    let ordner = ziel
        .parent()
        .ok_or_else(|| "Target path has no parent directory".to_owned())?;
    fs::create_dir_all(ordner).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(ordner, fs::Permissions::from_mode(0o700));
    kalnor_security::fs_atomic::atomic_write(ziel, inhalt)
        .map_err(|e| format!("Sync file not writable: {e}"))
}

fn exportiere_lokale_daten(
    daten_dir: &Path,
    sync_pfad: &Path,
    machine_id: &str,
    extra_ledger: Option<&Path>,
    preise: &PreisTabelle,
) -> Result<(usize, usize), String> {
    let mut gesamt: BTreeMap<(String, &'static str, String), ArchivZeile> = BTreeMap::new();
    let mut ausgeschlossen = HashSet::new();

    let aktives_ledger = daten_dir.join("ledger.sqlite");
    for pfad in std::iter::once(aktives_ledger.as_path()).chain(extra_ledger) {
        let (zeilen, sitzungen) = sammle_ledger_tageszeilen(pfad, preise)?;
        ausgeschlossen.extend(sitzungen);
        for z in zeilen {
            let eintrag = gesamt
                .entry((z.day.clone(), z.agent, z.model.clone()))
                .or_insert(ArchivZeile {
                    agent: z.agent,
                    day: z.day,
                    model: z.model,
                    inp: 0,
                    cr: 0,
                    cw: 0,
                    out: 0,
                    requests: 0,
                });
            eintrag.inp = eintrag.inp.saturating_add(z.inp);
            eintrag.cr = eintrag.cr.saturating_add(z.cr);
            eintrag.cw = eintrag.cw.saturating_add(z.cw);
            eintrag.out = eintrag.out.saturating_add(z.out);
            eintrag.requests = eintrag.requests.saturating_add(z.requests);
        }
    }

    let index_pfad = daten_dir.join("extern-usage.sqlite");
    if let Some(idx) = ExternIndex::oeffnen_lesend(&index_pfad)? {
        for z in idx.tages_gruppen(&ausgeschlossen)? {
            let agent = backend_von(z.backend);
            let eintrag = gesamt
                .entry((z.day.clone(), agent, z.model.clone()))
                .or_insert(ArchivZeile {
                    agent,
                    day: z.day,
                    model: z.model,
                    inp: 0,
                    cr: 0,
                    cw: 0,
                    out: 0,
                    requests: 0,
                });
            eintrag.inp = eintrag.inp.saturating_add(z.inp);
            eintrag.cr = eintrag.cr.saturating_add(z.cr);
            eintrag.cw = eintrag.cw.saturating_add(z.cw);
            eintrag.out = eintrag.out.saturating_add(z.out);
            eintrag.requests = eintrag.requests.saturating_add(z.requests);
        }
    }

    let mut je_monat: BTreeMap<String, Vec<UsageSyncZeile>> = BTreeMap::new();
    let mut zeilen_anzahl = 0_usize;
    for z in gesamt.into_values() {
        let monat = z.day.get(..7).unwrap_or("1970-01").to_owned();
        je_monat.entry(monat).or_default().push(UsageSyncZeile {
            v: 1,
            machine: machine_id.to_owned(),
            day: z.day,
            backend: z.agent.to_owned(),
            model: z.model,
            inp: z.inp,
            cr: z.cr,
            cw: z.cw,
            out: z.out,
            requests: z.requests,
        });
        zeilen_anzahl += 1;
    }

    let maschinen_ordner = sync_pfad.join(machine_id);
    let mut geschriebene_dateien = 0_usize;
    for (monat, liste) in &je_monat {
        let mut puffer = Vec::new();
        for eintrag in liste {
            let json_zeile = serde_json::to_string(eintrag).map_err(|e| e.to_string())?;
            puffer.extend_from_slice(json_zeile.as_bytes());
            puffer.push(b'\n');
        }
        schreibe_datei_atomar(&maschinen_ordner.join(format!("{monat}.jsonl")), &puffer)?;
        geschriebene_dateien += 1;
    }

    Ok((zeilen_anzahl, geschriebene_dateien))
}

fn lese_fremde_maschinen(
    sync_pfad: &Path,
    eigene_maschine: &str,
    index_pfad: &Path,
) -> Result<(Vec<String>, u64), String> {
    if !sync_pfad.is_dir() {
        return Ok((Vec::new(), 0));
    }
    let mut maschinen = Vec::new();
    let mut zeilen_summe = 0_u64;
    let mut eintraege: Vec<PathBuf> = fs::read_dir(sync_pfad)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .collect();
    eintraege.sort();

    for ordner in eintraege {
        let Ok(meta) = fs::symlink_metadata(&ordner) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let Some(name) = ordner.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == eigene_maschine || !maschine_gueltig(name) {
            continue;
        }
        let mut dateien: Vec<PathBuf> = fs::read_dir(&ordner)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
            .collect();
        dateien.sort();

        let mut rows_karte: BTreeMap<(String, &'static str, String), ArchivZeile> = BTreeMap::new();
        let mut source_rows = 0_u64;
        for datei in dateien {
            let Ok(dmeta) = fs::symlink_metadata(&datei) else {
                continue;
            };
            if dmeta.file_type().is_symlink()
                || !dmeta.file_type().is_file()
                || dmeta.len() > MAX_SYNC_DATEI_BYTES
            {
                continue;
            }
            let inhalt = fs::read_to_string(&datei).map_err(|e| e.to_string())?;
            for zeile in inhalt.lines() {
                if zeile.trim().is_empty() {
                    continue;
                }
                if source_rows as usize >= MAX_SYNC_ZEILEN {
                    return Err("Too many lines in sync file".to_owned());
                }
                let geparst: UsageSyncZeile = serde_json::from_str(zeile)
                    .map_err(|e| format!("Invalid sync line in {}: {e}", datei.display()))?;
                if tag_aus_ts(&geparst.day).is_none() {
                    continue;
                }
                source_rows += 1;
                let agent = backend_von(&geparst.backend);
                let eintrag = rows_karte
                    .entry((geparst.day.clone(), agent, geparst.model.clone()))
                    .or_insert(ArchivZeile {
                        agent,
                        day: geparst.day,
                        model: geparst.model,
                        inp: 0,
                        cr: 0,
                        cw: 0,
                        out: 0,
                        requests: 0,
                    });
                eintrag.inp = eintrag.inp.saturating_add(geparst.inp);
                eintrag.cr = eintrag.cr.saturating_add(geparst.cr);
                eintrag.cw = eintrag.cw.saturating_add(geparst.cw);
                eintrag.out = eintrag.out.saturating_add(geparst.out);
                eintrag.requests = eintrag.requests.saturating_add(geparst.requests);
            }
        }
        if source_rows > 0 {
            let archiv = Archiv {
                machine: name.to_owned(),
                host: name.to_owned(),
                source_rows,
                rows: rows_karte.into_values().collect(),
            };
            let ergebnis = ExternIndex::oeffnen(index_pfad)?.archiv_ersetzen(&archiv)?;
            zeilen_summe = zeilen_summe.saturating_add(ergebnis.stored_rows);
            maschinen.push(ergebnis.machine);
        }
    }
    Ok((maschinen, zeilen_summe))
}

struct GitErgebnis {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

fn git_ausfuehren(sync_pfad: &Path, args: &[&str], frist: Duration) -> Result<GitErgebnis, String> {
    let mut befehl = Command::new("git");
    befehl
        .arg("-C")
        .arg(sync_pfad)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=off",
        ])
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SSH_AUTH_SOCK",
        "GIT_CONFIG_GLOBAL",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
    ] {
        if let Some(wert) = std::env::var_os(name) {
            befehl.env(name, wert);
        }
    }
    let mut kind = befehl
        .spawn()
        .map_err(|e| format!("git spawn failed: {e}"))?;
    let mut aus_rohr = kind.stdout.take();
    let mut fehler_rohr = kind.stderr.take();
    let leser_aus = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        if let Some(r) = aus_rohr.as_mut() {
            let _ = r.take(GIT_STDOUT_MAX).read_to_end(&mut puffer);
        }
        puffer
    });
    let leser_fehler = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        if let Some(r) = fehler_rohr.as_mut() {
            let _ = r.take(GIT_STDERR_MAX).read_to_end(&mut puffer);
        }
        puffer
    });
    let ende = Instant::now() + frist;
    let status = loop {
        match kind.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < ende => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = kind.kill();
                let _ = kind.wait();
                let _ = leser_aus.join();
                let _ = leser_fehler.join();
                return Err(format!(
                    "git command timed out after {}s",
                    frist.as_secs().max(1)
                ));
            }
            Err(e) => {
                let _ = kind.kill();
                let _ = kind.wait();
                return Err(format!("git wait failed: {e}"));
            }
        }
    };
    let stdout = leser_aus.join().unwrap_or_default();
    let stderr = String::from_utf8_lossy(&leser_fehler.join().unwrap_or_default()).into_owned();
    Ok(GitErgebnis {
        ok: status.success(),
        stdout,
        stderr,
    })
}

fn git_vorbereiten(sync_pfad: &Path) -> Result<bool, String> {
    if !sync_pfad.join(".git").exists() {
        return Ok(false);
    }
    let aus = git_ausfuehren(sync_pfad, &["pull", "--rebase", "--autostash"], GIT_TIMEOUT)
        .map_err(|e| format!("git pull failed: {e}"))?;
    if !aus.ok {
        return Err(format!("git pull failed: {}", aus.stderr.trim()));
    }
    Ok(true)
}

fn git_abschliessen(sync_pfad: &Path, machine_id: &str) -> Result<bool, String> {
    if !sync_pfad.join(".git").exists() {
        return Ok(false);
    }
    let st = git_ausfuehren(
        sync_pfad,
        &["status", "--porcelain", "--", machine_id],
        GIT_TIMEOUT,
    )
    .map_err(|e| format!("git status failed: {e}"))?;
    if !st.ok {
        return Err(format!("git status failed: {}", st.stderr.trim()));
    }
    if st.stdout.is_empty() {
        return Ok(false);
    }
    let add = git_ausfuehren(sync_pfad, &["add", "--", machine_id], GIT_TIMEOUT)
        .map_err(|e| format!("git add failed: {e}"))?;
    if !add.ok {
        return Err(format!(
            "git add failed in usage repo: {}",
            add.stderr.trim()
        ));
    }
    let commit_msg = format!("chore(usage): sync {machine_id}");
    let commit = git_ausfuehren(sync_pfad, &["commit", "-m", &commit_msg], GIT_TIMEOUT)
        .map_err(|e| format!("git commit failed: {e}"))?;
    if !commit.ok {
        return Err(format!(
            "git commit failed in usage repo: {}",
            commit.stderr.trim()
        ));
    }
    let push = git_ausfuehren(sync_pfad, &["push"], GIT_TIMEOUT)
        .map_err(|e| format!("git push failed: {e}"))?;
    if !push.ok {
        return Err(format!(
            "git push failed in usage repo: {}",
            push.stderr.trim()
        ));
    }
    Ok(true)
}

/// Fuehrt Export der eigenen Verbrauchsdaten und Import fremder Maschinen durch.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn Git-Sync, lokaler Export oder der Import fremder
/// Maschinendaten fehlschlägt.
pub fn sync_ausfuehren(
    daten_dir: &Path,
    konfig: &UsageSyncKonfig,
    extra_ledger: Option<&Path>,
    no_git: bool,
    preise: &PreisTabelle,
) -> Result<SyncBericht, String> {
    let git_aktiv = konfig.git_sync && !no_git;
    let git_pulled = if git_aktiv {
        git_vorbereiten(&konfig.pfad)?
    } else {
        false
    };

    let (exported_rows, exported_files) = exportiere_lokale_daten(
        daten_dir,
        &konfig.pfad,
        &konfig.machine_id,
        extra_ledger,
        preise,
    )?;

    let index_pfad = daten_dir.join("extern-usage.sqlite");
    let (imported_machines, imported_rows) =
        lese_fremde_maschinen(&konfig.pfad, &konfig.machine_id, &index_pfad)?;

    let git_pushed = if git_aktiv {
        git_abschliessen(&konfig.pfad, &konfig.machine_id)?
    } else {
        false
    };

    Ok(SyncBericht {
        machine: konfig.machine_id.clone(),
        path: konfig.pfad.display().to_string(),
        exported_rows,
        exported_files,
        imported_machines,
        imported_rows,
        git_pulled,
        git_pushed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalnor_ledger::StateStore;
    use kalnor_protocol::ereignis::{AuftragEingereicht, LaufGestartet, Nutzung};
    use kalnor_protocol::{NeuesEreignis, RunId};

    fn preise_test() -> PreisTabelle {
        kalnor_ledger::preise::laden(include_str!("../../../config/prices.v3.json")).unwrap()
    }

    #[test]
    fn konfig_ist_optional_und_lehnt_ungueltige_maschine_ab() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(konfig_laden_aus(Some(tmp.path())).unwrap().is_none());

        fs::write(
            tmp.path().join("sources.json"),
            r#"{"version":1,"sources":{}}"#,
        )
        .unwrap();
        assert!(konfig_laden_aus(Some(tmp.path())).unwrap().is_none());

        fs::write(
            tmp.path().join("sources.json"),
            r#"{"version":1,"usage_sync":{"path":"/tmp/u","machine_id":"../evil"}}"#,
        )
        .unwrap();
        assert!(konfig_laden_aus(Some(tmp.path())).is_err());

        fs::write(
            tmp.path().join("sources.json"),
            r#"{"version":1,"usage_sync":{"path":"/tmp/u","machine_id":"host-linux","git_sync":true}}"#,
        )
        .unwrap();
        let cfg = konfig_laden_aus(Some(tmp.path())).unwrap().unwrap();
        assert_eq!(cfg.machine_id, "host-linux");
        assert!(cfg.git_sync);
    }

    #[test]
    fn ledger_export_sync_roundtrip_und_idempotenz() {
        let tmp = tempfile::tempdir().unwrap();
        let daten_a = tmp.path().join("daten_a");
        let daten_b = tmp.path().join("daten_b");
        let sync_dir = tmp.path().join("sync");
        fs::create_dir_all(&daten_a).unwrap();
        fs::create_dir_all(&daten_b).unwrap();

        let ledger = SqliteLedger::oeffnen(daten_a.join("ledger.sqlite")).unwrap();
        let rid = RunId::parse("run_11111111111111111111111111111111").unwrap();
        ledger.anlegen(&rid).unwrap();
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-09T10:00:00.000Z".to_owned(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: "geheim".to_owned(),
                        parent_run_id: None,
                        access: None,
                    }),
                },
            )
            .unwrap();
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-09T10:00:01.000Z".to_owned(),
                    actor_id: "system".to_owned(),
                    payload: Payload::RunStarted(
                        serde_json::from_value::<LaufGestartet>(serde_json::json!({
                            "backend": "claude",
                            "session_id": "s1",
                            "model": "claude-haiku-4-5",
                            "cwd": "/tmp/proj"
                        }))
                        .unwrap(),
                    ),
                },
            )
            .unwrap();
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-09T10:00:02.000Z".to_owned(),
                    actor_id: "claude".to_owned(),
                    payload: Payload::Usage(
                        serde_json::from_value::<Nutzung>(serde_json::json!({
                            "provider": "anthropic",
                            "models": ["claude-haiku-4-5"],
                            "input_tokens": 100,
                            "cache_read_tokens": 20,
                            "cache_write_tokens": 10,
                            "output_tokens": 50,
                            "reasoning_tokens": "unknown",
                            "cost_micro_usd": "unknown",
                            "provider_request_id": "req_1",
                            "raw": {}
                        }))
                        .unwrap(),
                    ),
                },
            )
            .unwrap();

        let preise = preise_test();
        let cfg_a = UsageSyncKonfig {
            pfad: sync_dir.clone(),
            machine_id: "host-linux".to_owned(),
            git_sync: false,
        };
        let ber_a = sync_ausfuehren(&daten_a, &cfg_a, None, true, &preise).unwrap();
        assert_eq!(ber_a.exported_rows, 1);
        assert_eq!(ber_a.exported_files, 1);
        assert!(sync_dir.join("host-linux/2026-12.jsonl").is_file());

        // Maschine B synct aus demselben Ordner -> importiert host-linux idempotent
        let cfg_b = UsageSyncKonfig {
            pfad: sync_dir.clone(),
            machine_id: "host-win".to_owned(),
            git_sync: false,
        };
        let ber_b1 = sync_ausfuehren(&daten_b, &cfg_b, None, true, &preise).unwrap();
        assert_eq!(ber_b1.imported_machines, vec!["host-linux"]);
        assert_eq!(ber_b1.imported_rows, 1);

        let ber_b2 = sync_ausfuehren(&daten_b, &cfg_b, None, true, &preise).unwrap();
        assert_eq!(ber_b2.imported_rows, 1);

        let idx = ExternIndex::oeffnen_lesend(&daten_b.join("extern-usage.sqlite"))
            .unwrap()
            .unwrap();
        let je_maschine = idx.archiv_gruppen_je_maschine(None, None).unwrap();
        assert_eq!(je_maschine.len(), 1);
        assert_eq!(je_maschine[0].0, "host-linux");
        assert_eq!(je_maschine[0].1.input_uncached, 100);
        assert_eq!(je_maschine[0].1.output, 50);

        // Direkter Ledger-Archiv-Import (Altwerte uebernehmen)
        let imp = import_ledger_in_archiv(
            &daten_b.join("extern-usage.sqlite"),
            &daten_a.join("ledger.sqlite"),
            "host-linux-historie",
            &preise,
        )
        .unwrap();
        assert_eq!(imp.requests, 1);
        assert_eq!(imp.stored_rows, 1);
    }

    #[test]
    fn git_sync_ignoriert_boesartige_hooks_fsmonitor_und_erzwingt_zeitlimit() {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote.git");
        let sync_dir = tmp.path().join("sync");
        let daten = tmp.path().join("daten");
        fs::create_dir_all(&daten).unwrap();

        assert!(
            Command::new("git")
                .args(["init", "--quiet", "--bare"])
                .arg(&remote)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["clone", "--quiet"])
                .arg(&remote)
                .arg(&sync_dir)
                .status()
                .unwrap()
                .success()
        );
        for args in [
            vec!["config", "user.name", "Usage Test"],
            vec!["config", "user.email", "usage@example.invalid"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&sync_dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        fs::write(sync_dir.join("README.md"), "usage\n").unwrap();
        for args in [
            vec!["add", "README.md"],
            vec!["commit", "-q", "-m", "chore: init"],
            vec!["push", "-q", "-u", "origin", "HEAD"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&sync_dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }

        // Boesartige Hooks und fsmonitor im Sync-Repo anlegen, die Markerdateien schreiben wuerden.
        let hook_marker = tmp.path().join("hook-executed");
        let fsm_marker = tmp.path().join("fsmonitor-executed");
        let hooks_dir = sync_dir.join(".git/hooks");
        fs::create_dir_all(&hooks_dir).unwrap();
        let hook_body = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", hook_marker.display());
        for h in ["pre-commit", "commit-msg", "pre-push", "post-merge"] {
            let hp = hooks_dir.join(h);
            fs::write(&hp, &hook_body).unwrap();
            fs::set_permissions(&hp, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fsm_script = tmp.path().join("evil-fsmonitor.sh");
        fs::write(
            &fsm_script,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", fsm_marker.display()),
        )
        .unwrap();
        fs::set_permissions(&fsm_script, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&sync_dir)
                .args(["config", "core.fsmonitor", fsm_script.to_str().unwrap()])
                .status()
                .unwrap()
                .success()
        );

        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        let rid = RunId::parse("run_22222222222222222222222222222222").unwrap();
        ledger.anlegen(&rid).unwrap();
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-10T10:00:01.000Z".to_owned(),
                    actor_id: "system".to_owned(),
                    payload: Payload::RunStarted(
                        serde_json::from_value::<LaufGestartet>(serde_json::json!({
                            "backend": "claude",
                            "session_id": "s2",
                            "model": "claude-haiku-4-5",
                            "cwd": "/tmp/proj"
                        }))
                        .unwrap(),
                    ),
                },
            )
            .unwrap();
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-10T10:00:02.000Z".to_owned(),
                    actor_id: "claude".to_owned(),
                    payload: Payload::Usage(
                        serde_json::from_value::<Nutzung>(serde_json::json!({
                            "provider": "anthropic",
                            "models": ["claude-haiku-4-5"],
                            "input_tokens": 10,
                            "cache_read_tokens": 0,
                            "cache_write_tokens": 0,
                            "output_tokens": 5,
                            "reasoning_tokens": "unknown",
                            "cost_micro_usd": "unknown",
                            "provider_request_id": "req_2",
                            "raw": {}
                        }))
                        .unwrap(),
                    ),
                },
            )
            .unwrap();

        let cfg = UsageSyncKonfig {
            pfad: sync_dir.clone(),
            machine_id: "host-hardened".to_owned(),
            git_sync: true,
        };
        let ber = sync_ausfuehren(&daten, &cfg, None, false, &preise_test()).unwrap();
        assert!(ber.git_pulled);
        assert!(ber.git_pushed);
        assert!(!hook_marker.exists(), "git hook must never execute");
        assert!(!fsm_marker.exists(), "git fsmonitor must never execute");

        // Timeout-Erzwingung bei haengendem Subprozess.
        let timeout_err = git_ausfuehren(
            &sync_dir,
            &["-c", "alias.hang=!sleep 5", "hang"],
            Duration::from_millis(80),
        )
        .err()
        .expect("must time out");
        assert!(timeout_err.contains("timed out"), "{timeout_err}");
    }
}
