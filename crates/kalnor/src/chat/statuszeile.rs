//! Status des Terminal-Chats aus der Sitzung und den Meldungen ihres letzten Laufs.

use std::path::Path;

use kalnor_protokoll::ereignis::RatenlimitStatus;
use kalnor_protokoll::{Ereignis, Payload, QuotaArt};

use super::Einstellungen;
use crate::backend::Backend;
use crate::terminal::terminal_sicher_zeile;

/// Letzter bekannter Wochenrest. Ein Backendwechsel oder Reset macht ihn unsichtbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Wochenrest {
    backend: Backend,
    promille: u64,
    reset: u64,
}

impl Wochenrest {
    fn neu(backend: Backend, verbraucht: u64, reset: u64) -> Option<Self> {
        Some(Self {
            backend,
            promille: 1000_u64.checked_sub(verbraucht)?,
            reset,
        })
    }

    fn anzeige(self, backend: Backend, jetzt: u64) -> Option<String> {
        if backend != self.backend || jetzt >= self.reset {
            return None;
        }
        let prozent = self.promille / 10;
        let zehntel = self.promille % 10;
        let anteil = if zehntel == 0 {
            prozent.to_string()
        } else {
            format!("{prozent},{zehntel}")
        };
        Some(format!("Woche {anteil} % frei (letzter Lauf)"))
    }
}

/// Liest das allgemeine Wochenfenster aus den bereits geladenen Ereignissen
/// eines Laufs. Eine neuere unvollstaendige Wochenmeldung ersetzt die vorige.
pub(super) fn woche(ereignisse: &[Ereignis]) -> Option<Wochenrest> {
    for ereignis in ereignisse.iter().rev() {
        match &ereignis.payload {
            Payload::QuotaObserved(quota)
                if quota.backend == "codex"
                    && quota.source == "codex_exec_json"
                    && quota.kind == QuotaArt::Window =>
            {
                for slot in ["secondary", "primary"] {
                    let fenster = &quota.values[slot];
                    if fenster["window_minutes"].as_u64() == Some(7 * 24 * 60) {
                        return Wochenrest::neu(
                            Backend::Codex,
                            fenster["used_per_mille"].as_u64()?,
                            fenster["resets_at"].as_u64()?,
                        );
                    }
                }
            }
            Payload::RateLimit(limit)
                if ereignis.actor_id == "claude-runner"
                    && limit
                        .window
                        .bekannt()
                        .is_some_and(|name| name == "seven_day") =>
            {
                let verbraucht = *limit.utilization.bekannt()?;
                if limit.status == RatenlimitStatus::Rejected && verbraucht != 1000 {
                    return None;
                }
                return Wochenrest::neu(Backend::Claude, verbraucht, *limit.resets_at.bekannt()?);
            }
            _ => {}
        }
    }
    None
}

/// Einzeiliger Arbeitsordner, innerhalb des Home-Verzeichnisses mit Tilde.
pub(super) fn ordner(cwd: &Path) -> String {
    let gekuerzt = std::env::home_dir()
        .and_then(|home| cwd.strip_prefix(home).ok())
        .map(|relativ| {
            if relativ.as_os_str().is_empty() {
                "~".to_owned()
            } else {
                format!("~/{}", relativ.display())
            }
        });
    terminal_sicher_zeile(&gekuerzt.unwrap_or_else(|| cwd.display().to_string())).into_owned()
}

/// Projektname und aktuelle Git-Referenz fuer den festen Kopf des Chats.
pub(super) fn projekt(cwd: &Path) -> String {
    let name = cwd.file_name().unwrap_or(cwd.as_os_str()).to_string_lossy();
    let name = terminal_sicher_zeile(&name);
    match crate::git_worktree::aktueller_branch(cwd) {
        Some(branch) => format!("{name} / {}", terminal_sicher_zeile(&branch)),
        None => name.into_owned(),
    }
}

/// Sitzungszustand und Laufmetadaten fuer die feste Statuszeile.
pub(super) fn text(
    einst: &Einstellungen,
    zustand: &str,
    bilder: usize,
    wochenrest: Option<Wochenrest>,
    kontingent: &str,
) -> String {
    let standard_modell;
    let (modell, modell_standard) = match einst.modell.as_deref() {
        Some(modell) => (modell, false),
        None => {
            standard_modell = einst
                .backend
                .standard_modell()
                .unwrap_or_else(|| "Standardmodell".to_owned());
            (standard_modell.as_str(), true)
        }
    };
    let modell = format!(
        "{}/{}{}",
        terminal_sicher_zeile(einst.backend.name()),
        terminal_sicher_zeile(modell),
        if modell_standard { " (Standard)" } else { "" }
    );
    let reasoning = einst.reasoning.as_deref().unwrap_or("Standard");
    let reasoning = format!(
        "Reasoning {reasoning}{}",
        if einst.reasoning.is_none() {
            " (Standard)"
        } else {
            ""
        }
    );
    let mut teile = vec![
        terminal_sicher_zeile(zustand).into_owned(),
        format!("Zugriff {}", terminal_sicher_zeile(&einst.zugriff)),
        modell,
        reasoning,
    ];
    if bilder > 0 {
        teile.push(format!("Bilder {bilder}"));
    }
    if let Some(rest) =
        wochenrest.and_then(|rest| rest.anzeige(einst.backend, crate::befehle::jetzt_unix()))
    {
        teile.push(rest);
    }
    if !kontingent.is_empty() {
        teile.push(format!("Kontingent {kontingent}"));
    }
    teile.push(concat!("v", env!("CARGO_PKG_VERSION")).to_owned());
    teile.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalnor_protokoll::ereignis::Ratenlimit;
    use kalnor_protokoll::{QuotaBeobachtet, Wert};
    use serde_json::json;

    fn ereignis(akteur: &str, payload: Payload) -> Ereignis {
        Ereignis {
            actor_id: akteur.to_owned(),
            schema_version: 0,
            run_id: String::new(),
            seq: 0,
            ts: String::new(),
            prev_hash: String::new(),
            payload,
        }
    }

    #[test]
    fn wochenrest_gehoert_zu_backend_fenster_und_reset() {
        let codex = |minuten, verbraucht| {
            ereignis(
                "codex-runner",
                Payload::QuotaObserved(QuotaBeobachtet {
                    backend: "codex".into(),
                    kind: QuotaArt::Window,
                    values: json!({"secondary": {"window_minutes": minuten, "used_per_mille": verbraucht, "resets_at": 200}}),
                    source: "codex_exec_json".into(),
                    observed_at: 100,
                }),
            )
        };
        let rest = woche(&[codex(10080, 234), codex(300, 444)]).expect("Wochenfenster");
        assert_eq!(
            rest.anzeige(Backend::Codex, 199).as_deref(),
            Some("Woche 76,6 % frei (letzter Lauf)")
        );
        assert!(rest.anzeige(Backend::Codex, 200).is_none());
        assert!(rest.anzeige(Backend::Codex, 201).is_none());
        assert!(rest.anzeige(Backend::Claude, 150).is_none());
        for (verbraucht, erwartet) in [
            (0, Some(1000)),
            (999, Some(1)),
            (1000, Some(0)),
            (1001, None),
        ] {
            assert_eq!(
                woche(&[codex(10080, 234), codex(10080, verbraucht)]).map(|w| w.promille),
                erwartet
            );
        }
        let claude = |name: &str, anteil| {
            ereignis(
                "claude-runner",
                Payload::RateLimit(Ratenlimit {
                    status: RatenlimitStatus::Allowed,
                    window: Wert::Bekannt(name.to_owned()),
                    utilization: anteil,
                    resets_at: Wert::Bekannt(200),
                }),
            )
        };
        assert!(woche(&[claude("seven_day_sonnet", Wert::Bekannt(500))]).is_none());
        assert_eq!(
            woche(&[claude("seven_day", Wert::Bekannt(400))])
                .and_then(|w| w.anzeige(Backend::Claude, 150))
                .as_deref(),
            Some("Woche 60 % frei (letzter Lauf)")
        );
        assert!(
            woche(&[
                claude("seven_day", Wert::Bekannt(400)),
                claude("seven_day", Wert::Unbekannt)
            ])
            .is_none()
        );
    }

    #[test]
    fn modell_und_arbeitsordner_bleiben_einzeilig() {
        let tmp = tempfile::tempdir().expect("temporärer Ordner");
        let ordner = tmp.path().join("über\nZeilen");
        std::fs::create_dir(&ordner).expect("Unterordner");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q", "--initial-branch=feat/anzeige"])
                .arg(tmp.path())
                .status()
                .expect("Test-Repository")
                .success()
        );
        let mut einst = Einstellungen {
            backend: Backend::Lokal,
            modell: Some("mein\x1b[2Jmodell".to_owned()),
            zugriff: "read".to_owned(),
            reasoning: Some("high".to_owned()),
            cwd: ordner,
            mcp: vec![],
            mcp_write: vec![],
            skills: None,
        };
        let zeile = text(&einst, "Bereit", 1, None, "");
        assert!(
            zeile.starts_with(
                "Bereit · Zugriff read · local/meinmodell · Reasoning high · Bilder 1"
            )
        );
        assert_eq!(projekt(&einst.cwd), "über\\nZeilen / feat/anzeige");
        assert!(!zeile.contains("feat/anzeige"));
        assert!(zeile.chars().all(|c| !c.is_control()));
        einst.modell = None;
        einst.reasoning = None;
        assert!(
            text(&einst, "Bereit", 0, None, "")
                .contains("(Standard) · Reasoning Standard (Standard)")
        );
        if let Some(home) = std::env::home_dir() {
            assert_eq!(super::ordner(&home), "~");
            assert_eq!(super::ordner(&home.join("test")), "~/test");
        }
    }
}
