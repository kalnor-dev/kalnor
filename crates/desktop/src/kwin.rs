//! Fensterliste und aktives Fenster aus KWin: ein kurzes KWin-Skript meldet
//! per `callDBus` an einen eigenen, nur fuer diese Abfrage benannten Dienst am
//! Session-Bus. Das Skript wird je Abfrage frisch geladen und wieder entladen.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;
use zbus::Connection;

use crate::fehler::{Ergebnis, fehler};
use crate::fenster::Fenster;

struct Melder(mpsc::UnboundedSender<(String, String)>);

#[zbus::interface(name = "org.kalnor.Desktop")]
impl Melder {
    fn melde(&self, nonce: String, json: String) {
        let _ = self.0.send((nonce, json));
    }
}

/// Session-Bus-Anbindung fuer KWin-Skriptabfragen und Fensteraktivierung.
pub struct Kwin {
    verbindung: Connection,
    name: String,
    empfang: mpsc::UnboundedReceiver<(String, String)>,
    zaehler: u64,
    ordner: PathBuf,
}

/// Skripttext; `name` und `nonce` sind geprueft (nur `[A-Za-z0-9._]`).
#[must_use]
pub fn skript(name: &str, nonce: &str) -> String {
    format!(
        r#"(function () {{
  var akt = workspace.activeWindow;
  var aus = [];
  workspace.windowList().forEach(function (w) {{
    var g = w.frameGeometry;
    aus.push({{uuid: String(w.internalId), klasse: String(w.resourceClass),
      desktop: String(w.desktopFileName), titel: String(w.caption),
      x: g.x, y: g.y, b: g.width, h: g.height, aktiv: (akt !== null && w === akt), minimiert: Boolean(w.minimized), pid: Number(w.pid)}});
  }});
  callDBus("{name}", "/Fenster", "org.kalnor.Desktop", "Melde", "{nonce}", JSON.stringify(aus));
}})();
"#
    )
}

/// Skript, das genau das Fenster mit dieser UUID aktiviert und nach vorn holt.
/// Minimierte Fenster werden nicht angefasst (Antwort "minimiert"). `uuid` ist
/// geprueft (nur Hex, `-`, geschweifte Klammern).
#[must_use]
pub fn aktivieren_skript(name: &str, nonce: &str, uuid: &str) -> String {
    format!(
        r#"(function () {{
  var ziel = null;
  workspace.windowList().forEach(function (w) {{
    if (String(w.internalId) === "{uuid}") {{ ziel = w; }}
  }});
  var antwort = "fehlt";
  if (ziel !== null) {{
    if (ziel.minimized) {{ antwort = "minimiert"; }}
    else {{ workspace.activeWindow = ziel; antwort = "ok"; }}
  }}
  callDBus("{name}", "/Fenster", "org.kalnor.Desktop", "Melde", "{nonce}", antwort);
}})();
"#
    )
}

fn sicher_uuid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-' || c == '{' || c == '}')
}

fn sicher(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

impl Kwin {
    /// Verbindet mit dem Session-Bus und belegt den Dienstnamen.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn der Session-Bus nicht erreichbar ist,
    /// `XDG_RUNTIME_DIR` fehlt oder der Skriptordner nicht angelegt werden kann.
    pub async fn verbinden() -> Ergebnis<Self> {
        let (tx, empfang) = mpsc::unbounded_channel();
        static LFD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = format!(
            "org.kalnor.Desktop.p{}x{}",
            std::process::id(),
            LFD.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let verbindung = zbus::connection::Builder::session()
            .name(name.clone())
            .serve_at("/Fenster", Melder(tx))
            .build()
            .await
            .map_err(|e| fehler(format!("Session-Bus: {e}")))?;
        let rt = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| fehler("XDG_RUNTIME_DIR fehlt"))?;
        let ordner = rt.join("kalnor-desktop");
        std::fs::create_dir_all(&ordner).map_err(|e| fehler(format!("Skriptordner: {e}")))?;
        Ok(Self {
            verbindung,
            name,
            empfang,
            zaehler: 0,
            ordner,
        })
    }

    /// Alle Fenster, das aktive mit `aktiv=true`.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler` bei ungueltigem Namen/Nonce, Schreibfehlern,
    /// KWin-Skript-/DBus-Fehlern oder ungueltiger JSON-Antwort.
    pub async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        self.zaehler += 1;
        let nonce = format!("n{}x{}", std::process::id(), self.zaehler);
        if !sicher(&self.name) || !sicher(&nonce) {
            return Err(fehler("Name/Nonce ungueltig"));
        }
        // Alte Antworten verwerfen.
        while self.empfang.try_recv().is_ok() {}
        let datei = self.ordner.join(format!("{nonce}.js"));
        std::fs::write(&datei, skript(&self.name, &nonce))
            .map_err(|e| fehler(format!("Skript schreiben: {e}")))?;
        let ergebnis = self.ausfuehren(&datei, &nonce).await;
        let _ = std::fs::remove_file(&datei);
        serde_json::from_str(&ergebnis?).map_err(|e| fehler(format!("Fensterliste ungueltig: {e}")))
    }

    /// Aktiviert das Fenster mit dieser UUID und holt es nach vorn. Ob KWin es
    /// danach als aktiv meldet, prueft der Aufrufer per Abfrage (Fokus ist asynchron).
    ///
    /// # Errors
    ///
    /// Liefert `Fehler` bei ungueltiger UUID, Schreib-/DBus-Fehlern, wenn das
    /// Fenster minimiert ist oder nicht gefunden wurde.
    pub async fn aktivieren(&mut self, uuid: &str) -> Ergebnis<()> {
        if !sicher_uuid(uuid) {
            return Err(fehler("Fenster-UUID ungueltig"));
        }
        self.zaehler += 1;
        let nonce = format!("n{}x{}", std::process::id(), self.zaehler);
        if !sicher(&self.name) || !sicher(&nonce) {
            return Err(fehler("Name/Nonce ungueltig"));
        }
        while self.empfang.try_recv().is_ok() {}
        let datei = self.ordner.join(format!("{nonce}.js"));
        std::fs::write(&datei, aktivieren_skript(&self.name, &nonce, uuid))
            .map_err(|e| fehler(format!("Skript schreiben: {e}")))?;
        let ergebnis = self.ausfuehren(&datei, &nonce).await;
        let _ = std::fs::remove_file(&datei);
        match ergebnis?.as_str() {
            "ok" => Ok(()),
            "minimiert" => Err(fehler("Fenster minimiert: nicht aktiviert")),
            _ => Err(fehler("Fenster nicht gefunden: nicht aktiviert")),
        }
    }

    async fn ausfuehren(&mut self, datei: &std::path::Path, nonce: &str) -> Ergebnis<String> {
        let scripting = zbus::Proxy::new(
            &self.verbindung,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        )
        .await
        .map_err(|e| fehler(format!("KWin nicht erreichbar: {e}")))?;
        let plugin = format!("kalnor_desktop_{nonce}");
        let id: i32 = scripting
            .call(
                "loadScript",
                &(datei.to_string_lossy().as_ref(), plugin.as_str()),
            )
            .await
            .map_err(|e| fehler(format!("loadScript: {e}")))?;
        let skript_proxy = zbus::Proxy::new(
            &self.verbindung,
            "org.kde.KWin",
            format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
        )
        .await
        .map_err(|e| fehler(format!("Script-Objekt: {e}")))?;
        let lauf: Ergebnis<()> = skript_proxy
            .call("run", &())
            .await
            .map_err(|e| fehler(format!("Skript run: {e}")));
        let antwort = if lauf.is_ok() {
            tokio::time::timeout(Duration::from_secs(3), async {
                while let Some((n, json)) = self.empfang.recv().await {
                    if n == nonce {
                        return Some(json);
                    }
                }
                None
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let _: Result<bool, _> = scripting.call("unloadScript", &(plugin.as_str(),)).await;
        lauf?;
        antwort.ok_or_else(|| fehler("KWin-Skript antwortete nicht"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skript_enthaelt_name_und_nonce() {
        let s = skript("org.kalnor.Desktop.p1", "n1x2");
        assert!(s.contains("\"org.kalnor.Desktop.p1\"") && s.contains("\"n1x2\""));
        assert!(s.contains("workspace.windowList()") && s.contains("w.minimized"));
    }

    #[test]
    fn aktivieren_skript_und_uuid_pruefung() {
        let s = aktivieren_skript("org.kalnor.Desktop.p1", "n1x2", "{ab12-34}");
        assert!(s.contains("workspace.activeWindow = ziel") && s.contains("\"{ab12-34}\""));
        assert!(s.contains("ziel.minimized"));
        assert!(sicher_uuid("{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}"));
        assert!(!sicher_uuid("a\"b") && !sicher_uuid("") && !sicher_uuid("x;y"));
    }

    #[test]
    fn nur_sichere_zeichen() {
        assert!(sicher("a.b_C1"));
        assert!(!sicher("a\"b"));
        assert!(!sicher(""));
    }
}
