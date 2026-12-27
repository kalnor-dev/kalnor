//! Nur in einer isolierten virtuellen KWin-Sitzung (`tests/virtuell.fish`), nie am
//! echten Desktop: echte Fensterliste ueber das KWin-Skript, Eingaben als Mock.
//! Ohne `KALNOR_DESKTOP_VIRTUELL=1` wird ueberhaupt nichts verbunden.

#![cfg(all(target_os = "linux", feature = "portal"))]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use kalnor_desktop::fehler::{Ergebnis, fehler};
use kalnor_desktop::fenster::Fenster;
use kalnor_desktop::konfig::Konfig;
use kalnor_desktop::kwin::Kwin;
use kalnor_desktop::sitzung::{Achse, Backend, Frame, Sitzung, Strom};

fn virtuell() -> bool {
    std::env::var("KALNOR_DESKTOP_VIRTUELL").as_deref() == Ok("1")
}

/// Echte Fensterliste, Eingaben nur protokolliert.
struct Halb {
    kwin: Kwin,
    strom: Strom,
    eingaben: Vec<String>,
}

impl Backend for Halb {
    async fn start(&mut self) -> Ergebnis<Strom> {
        Ok(self.strom)
    }
    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        self.kwin.fenster().await
    }
    async fn aktivieren(&mut self, uuid: &str) -> Ergebnis<()> {
        self.kwin.aktivieren(uuid).await
    }
    async fn bild(&mut self) -> Ergebnis<Frame> {
        Err(fehler("kein Bild im Halb-Backend"))
    }
    async fn zeiger(&mut self, x: f64, y: f64) -> Ergebnis<()> {
        self.eingaben.push(format!("zeiger {x} {y}"));
        Ok(())
    }
    async fn knopf(&mut self, c: i32, g: bool) -> Ergebnis<()> {
        self.eingaben.push(format!("knopf {c} {g}"));
        Ok(())
    }
    async fn taste(&mut self, s: i32, g: bool) -> Ergebnis<()> {
        self.eingaben.push(format!("taste {s} {g}"));
        Ok(())
    }
    async fn rad(&mut self, _: Achse, s: i32) -> Ergebnis<()> {
        self.eingaben.push(format!("rad {s}"));
        Ok(())
    }
    async fn ende(&mut self) {}
}

#[tokio::test]
#[ignore = "braucht die virtuelle KWin-Sitzung aus tests/virtuell.fish"]
async fn echte_fensterliste_und_aktivpruefung() {
    if !virtuell() {
        eprintln!("uebersprungen: KALNOR_DESKTOP_VIRTUELL!=1");
        return;
    }
    let mut kwin = Kwin::verbinden()
        .await
        .expect("KWin der virtuellen Sitzung");
    let liste = kwin.fenster().await.expect("Fensterliste");
    eprintln!("Fenster: {liste:#?}");
    let rechner = liste
        .iter()
        .find(|f| f.hat_app_id("org.kde.kcalc"))
        .expect("kcalc muss laufen");
    assert!(rechner.b > 50.0 && rechner.h > 50.0);
    let (b, h) = (rechner.b, rechner.h);

    let dir = tempfile::tempdir().unwrap();
    let mut k = Konfig::standard(dir.path().join("notaus"));
    k.desktop_bedienen = true;
    k.modus = kalnor_desktop::konfig::SperrModus::Allowlist;
    for a in ["org.kde.kcalc", "org.kde.kate"] {
        k.setze(a, kalnor_desktop::konfig::AppZustand::Erlaubt);
    }
    let backend = Halb {
        kwin,
        strom: Strom::fenster(b, h),
        eingaben: vec![],
    };
    let mut s = Sitzung::neu(backend, k, Arc::new(AtomicBool::new(false))).unwrap();
    let t = Instant::now();
    s.start("org.kde.kcalc", t)
        .await
        .expect("Start mit echter Quellenpruefung");
    let aktiv = liste.iter().find(|f| f.aktiv).map(|f| f.klasse.clone());
    eprintln!("aktives Fenster: {aktiv:?}");
    if aktiv.as_deref() == Some("org.kde.kcalc") {
        s.klick(10.0, 10.0, "links", false, t)
            .await
            .expect("Klick in aktives kcalc");
        assert!(s.backend.eingaben.len() >= 3);
    } else {
        let e = s
            .klick(10.0, 10.0, "links", false, t)
            .await
            .expect_err("muss scheitern");
        eprintln!("erwartet abgelehnt: {e}");
        assert!(s.backend.eingaben.is_empty());
    }
}

/// Der Portal-Weg bis zum Zustimmungsdialog: Sitzung anlegen, Geraete und Quellen
/// waehlen, `Start` -> der KDE-Dialog erscheint als Fenster der Portal-Implementierung.
/// Ohne Klick auf den Dialog bleibt `Start` offen; der Test beendet die Sitzung danach.
#[tokio::test]
#[ignore = "braucht die virtuelle KWin-Sitzung aus tests/virtuell.fish"]
async fn portal_dialog_erscheint() {
    if !virtuell() {
        return;
    }
    let mut kwin = Kwin::verbinden().await.expect("KWin");
    let mut portal = kalnor_desktop::portal::PortalBackend::neu();
    let start = tokio::time::timeout(std::time::Duration::from_secs(12), portal.start());
    let sucher = async {
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            if let Ok(liste) = kwin.fenster().await {
                eprintln!(
                    "Fenster: {:?}",
                    liste
                        .iter()
                        .map(|f| (&f.klasse, &f.titel))
                        .collect::<Vec<_>>()
                );
                if let Some(f) = liste.iter().find(|f| f.klasse.contains("portal")) {
                    return Some(f.clone());
                }
            }
        }
        None
    };
    let (start_ergebnis, dialog) = tokio::join!(start, sucher);
    eprintln!("Start-Ergebnis: {start_ergebnis:?}");
    eprintln!("Dialogfenster: {dialog:?}");
    portal.ende().await;
    assert!(dialog.is_some(), "Zustimmungsdialog nicht erschienen");
}

/// Echte Fensterliste (KWin) und echter AT-SPI-Bus der virtuellen Sitzung; Eingaben
/// ueber Portal gibt es hier nie (jede Pixel-Eingabe schlaegt fehl).
struct Echt {
    kwin: Kwin,
    atspi: kalnor_desktop::atspi::Atspi,
}

impl Backend for Echt {
    async fn start(&mut self) -> Ergebnis<Strom> {
        Err(fehler("kein Portal im Hintergrund-Test"))
    }
    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        self.kwin.fenster().await
    }
    async fn aktivieren(&mut self, _: &str) -> Ergebnis<()> {
        Err(fehler("im Hintergrund wird nie aktiviert"))
    }
    async fn bild(&mut self) -> Ergebnis<Frame> {
        Err(fehler("kein Bild"))
    }
    async fn zeiger(&mut self, _: f64, _: f64) -> Ergebnis<()> {
        Err(fehler("keine Pixel-Eingabe"))
    }
    async fn knopf(&mut self, _: i32, _: bool) -> Ergebnis<()> {
        Err(fehler("keine Pixel-Eingabe"))
    }
    async fn taste(&mut self, _: i32, _: bool) -> Ergebnis<()> {
        Err(fehler("keine Pixel-Eingabe"))
    }
    async fn rad(&mut self, _: Achse, _: i32) -> Ergebnis<()> {
        Err(fehler("keine Pixel-Eingabe"))
    }
    async fn ende(&mut self) {
        self.atspi.loesen();
    }
    async fn a11y_binden(
        &mut self,
        app_id: &str,
        f: &[Fenster],
    ) -> Ergebnis<kalnor_desktop::a11y::App> {
        self.atspi.binden(app_id, f).await
    }
    async fn a11y_baum(
        &mut self,
        w: Option<&str>,
        g: kalnor_desktop::a11y::Grenzen,
    ) -> Ergebnis<kalnor_desktop::a11y::Knoten> {
        self.atspi.baum(w, g).await
    }
    async fn a11y_knoten(&mut self, id: &str) -> Ergebnis<kalnor_desktop::a11y::Knoten> {
        self.atspi.knoten(id).await
    }
    async fn a11y_aktion(&mut self, id: &str, i: usize) -> Ergebnis<bool> {
        self.atspi.aktion(id, i).await
    }
    async fn a11y_text_setzen(&mut self, id: &str, t: &str) -> Ergebnis<bool> {
        self.atspi.text_setzen(id, t).await
    }
    async fn a11y_wert_setzen(&mut self, id: &str, w: f64) -> Ergebnis<()> {
        self.atspi.wert_setzen(id, w).await
    }
}

fn finde<'a>(
    k: &'a serde_json::Value,
    pass: &dyn Fn(&serde_json::Value) -> bool,
    aus: &mut Vec<&'a serde_json::Value>,
) {
    if pass(k) {
        aus.push(k);
    }
    if let Some(kinder) = k["kinder"].as_array() {
        for kind in kinder {
            finde(kind, pass, aus);
        }
    }
}

/// kcalc ueber AT-SPI im Hintergrund: Bindung ueber die PID, Baum, Taste druecken,
/// Anzeige lesen; kein Fokuswechsel (kein `aktivieren`, keine Pixel-Eingabe).
#[tokio::test]
#[ignore = "braucht die virtuelle KWin-Sitzung aus tests/virtuell.fish"]
async fn kcalc_im_hintergrund_ueber_atspi() {
    if !virtuell() {
        return;
    }
    let kwin = Kwin::verbinden().await.expect("KWin");
    let atspi = kalnor_desktop::atspi::Atspi::verbinden()
        .await
        .expect("AT-SPI-Bus der virtuellen Sitzung");
    let dir = tempfile::tempdir().unwrap();
    let mut k = Konfig::standard(dir.path().join("notaus"));
    k.desktop_bedienen = true;
    k.modus = kalnor_desktop::konfig::SperrModus::Allowlist;
    k.setze("org.kde.kcalc", kalnor_desktop::konfig::AppZustand::Erlaubt);
    let mut s = Sitzung::neu(Echt { kwin, atspi }, k, Arc::new(AtomicBool::new(false))).unwrap();
    let t = Instant::now();
    // Falsche App: nie gebunden
    assert!(
        s.start_modus(
            "org.kde.kate",
            kalnor_desktop::sitzung::Modus::Hintergrund,
            t
        )
        .await
        .is_err()
    );
    let r = s
        .start_modus(
            "org.kde.kcalc",
            kalnor_desktop::sitzung::Modus::Hintergrund,
            t,
        )
        .await
        .expect("Hintergrundstart");
    eprintln!("Start: {}", antwort_text(r));
    let baum = antwort_text(s.baum(None, Some(10), t).await.expect("Baum"));
    eprintln!("BAUM: {baum}");
    let v: serde_json::Value = serde_json::from_str(&baum).unwrap();
    let wurzel = &v["baum_untrusted"];
    let mut tasten = Vec::new();
    finde(
        wurzel,
        &|n| {
            n["rolle"] == "push button"
                && ["7", "Sieben", "Seven"].contains(&n["name"].as_str().unwrap_or(""))
        },
        &mut tasten,
    );
    assert!(!tasten.is_empty(), "Taste 7 nicht im Baum");
    let id = tasten[0]["id"].as_str().unwrap().to_owned();
    let vorher = antwort_text(s.baum(None, Some(10), t).await.unwrap());
    let r = s
        .aktion(&id, Some("click"), t)
        .await
        .expect("Taste 7 druecken");
    eprintln!("Aktion: {}", antwort_text(r));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let nachher = antwort_text(s.baum(None, Some(10), t).await.unwrap());
    eprintln!("NACHHER: {nachher}");
    assert_ne!(
        vorher, nachher,
        "Baum hat sich nach dem Druck nicht geaendert"
    );
    let n: serde_json::Value = serde_json::from_str(&nachher).unwrap();
    let mut felder = Vec::new();
    finde(&n["baum_untrusted"], &|k| k["rolle"] == "text", &mut felder);
    eprintln!("ANZEIGE: {felder:?}");
    assert!(
        felder
            .iter()
            .any(|f| f["wert"].as_str().is_some_and(|w| w.contains('7'))),
        "Anzeige zeigt die 7 nicht"
    );
    // kein Fokuswechsel, keine Pixel-Eingabe: das Backend haette es verweigert
    s.stop().await.unwrap();
}

fn antwort_text(a: kalnor_desktop::sitzung::Antwort) -> String {
    match a {
        kalnor_desktop::sitzung::Antwort::Text(t)
        | kalnor_desktop::sitzung::Antwort::Bild { text: t, .. } => t,
    }
}
