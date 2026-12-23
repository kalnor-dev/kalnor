//! Hintergrund-Weg (AT-SPI) mit Mock-Backend: Baum, Aktionen, Passwortfelder,
//! falsche App, Auftragsvorgabe (App und Ende), Modus-Trennung, Protokoll nur mit Hash.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use kalnor_desktop::a11y::{App, Grenzen, Knoten};
use kalnor_desktop::fehler::{Ergebnis, fehler};
use kalnor_desktop::fenster::Fenster;
use kalnor_desktop::konfig::Konfig;
use kalnor_desktop::sitzung::{Achse, Antwort, Backend, Frame, Modus, Sitzung, Strom, Vorgabe};

const PFAD: &str = "/org/a11y/atspi/accessible/";

#[derive(Default)]
struct Z {
    fenster: Vec<Fenster>,
    knoten: HashMap<String, Knoten>,
    wurzel: Option<Knoten>,
    bindung_fehler: Option<String>,
    log: Vec<String>,
}

#[derive(Clone, Default)]
struct Mock(Arc<Mutex<Z>>);

impl Mock {
    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().log.clone()
    }
    fn push(&self, s: String) {
        self.0.lock().unwrap().log.push(s);
    }
}

impl Backend for Mock {
    async fn start(&mut self) -> Ergebnis<Strom> {
        self.push("portal-start".into());
        Err(fehler("Portal im Hintergrund-Test nie benutzt"))
    }
    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        Ok(self.0.lock().unwrap().fenster.clone())
    }
    async fn aktivieren(&mut self, uuid: &str) -> Ergebnis<()> {
        self.push(format!("aktivieren {uuid}"));
        Ok(())
    }
    async fn bild(&mut self) -> Ergebnis<Frame> {
        self.push("bild".into());
        Err(fehler("kein Bild"))
    }
    async fn zeiger(&mut self, _: f64, _: f64) -> Ergebnis<()> {
        self.push("eingabe".into());
        Ok(())
    }
    async fn knopf(&mut self, _: i32, _: bool) -> Ergebnis<()> {
        self.push("eingabe".into());
        Ok(())
    }
    async fn taste(&mut self, _: i32, _: bool) -> Ergebnis<()> {
        self.push("eingabe".into());
        Ok(())
    }
    async fn rad(&mut self, _: Achse, _: i32) -> Ergebnis<()> {
        self.push("eingabe".into());
        Ok(())
    }
    async fn ende(&mut self) {
        self.push("ende".into());
    }
    async fn a11y_binden(&mut self, app_id: &str, _f: &[Fenster]) -> Ergebnis<App> {
        if let Some(e) = self.0.lock().unwrap().bindung_fehler.clone() {
            return Err(fehler(e));
        }
        self.push(format!("binden {app_id}"));
        Ok(App {
            name: "kcalc".into(),
            pid: 4711,
        })
    }
    async fn a11y_baum(&mut self, wurzel: Option<&str>, g: Grenzen) -> Ergebnis<Knoten> {
        self.push(format!("baum {wurzel:?} {}", g.tiefe));
        self.0
            .lock()
            .unwrap()
            .wurzel
            .clone()
            .ok_or_else(|| fehler("kein Baum"))
    }
    async fn a11y_knoten(&mut self, id: &str) -> Ergebnis<Knoten> {
        self.0
            .lock()
            .unwrap()
            .knoten
            .get(id)
            .cloned()
            .ok_or_else(|| fehler("Knoten unbekannt"))
    }
    async fn a11y_aktion(&mut self, id: &str, index: usize) -> Ergebnis<bool> {
        self.push(format!("aktion {id} {index}"));
        Ok(true)
    }
    async fn a11y_text_setzen(&mut self, id: &str, text: &str) -> Ergebnis<bool> {
        self.push(format!("text {id} {}", text.len()));
        Ok(true)
    }
    async fn a11y_wert_setzen(&mut self, id: &str, wert: f64) -> Ergebnis<()> {
        self.push(format!("wert {id} {wert}"));
        Ok(())
    }
}

fn kfenster(titel: &str, pid: u32) -> Fenster {
    Fenster {
        uuid: "u1".into(),
        klasse: "org.kde.kcalc".into(),
        desktop: String::new(),
        titel: titel.into(),
        x: 0.0,
        y: 0.0,
        b: 200.0,
        h: 100.0,
        aktiv: false,
        minimiert: false,
        pid,
    }
}

fn kn(nr: u32, rolle: &str, name: &str) -> Knoten {
    Knoten {
        id: format!("{PFAD}{nr}"),
        rolle: rolle.into(),
        name: name.into(),
        ..Knoten::default()
    }
}

/// Rechner mit Taste 7, Anzeige 42, Passwortfeld, Textfeld und Regler.
fn baum() -> (Knoten, HashMap<String, Knoten>) {
    let mut taste = kn(2, "push button", "7");
    taste.aktionen = vec!["SetFocus".into(), "Press".into()];
    let mut anzeige = kn(3, "label", "Anzeige");
    anzeige.wert = Some("42".into());
    let mut pw = kn(4, "password text", "Eingabe");
    pw.rolle_nr = 40;
    pw.wert = Some("geheim-xyz".into());
    pw.bearbeitbar = true;
    let mut feld = kn(5, "text", "Notiz");
    feld.bearbeitbar = true;
    let mut regler = kn(6, "slider", "Lautstaerke");
    regler.wert_setzbar = true;
    regler.wert = Some("3".into());
    let mut aus = kn(7, "push button", "Aus");
    aus.aktionen = vec!["Press".into()];
    aus.zustaende = vec!["disabled".into()];
    let mut term = kn(8, "terminal", "Konsole");
    term.rolle_nr = kalnor_desktop::a11y::ROLLE_TERMINAL;
    term.wert = Some("secret-term-output".into());
    term.bearbeitbar = true;
    term.wert_setzbar = true;
    term.aktionen = vec!["SetFocus".into()];
    let mut wurzel = kn(1, "frame", "Rechner");
    wurzel.kinder = vec![
        taste.clone(),
        anzeige.clone(),
        pw.clone(),
        feld.clone(),
        regler.clone(),
        aus.clone(),
        term.clone(),
    ];
    let mut karte = HashMap::new();
    for k in [wurzel.clone(), taste, anzeige, pw, feld, regler, aus, term] {
        karte.insert(k.id.clone(), k);
    }
    (wurzel, karte)
}

struct Aufbau {
    s: Sitzung<Mock>,
    m: Mock,
    dir: tempfile::TempDir,
    t0: Instant,
}

fn aufbau(vorgabe: Option<Vorgabe>, fenster: Vec<Fenster>) -> Aufbau {
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    {
        let (wurzel, karte) = baum();
        let mut z = m.0.lock().unwrap();
        z.fenster = fenster;
        z.wurzel = Some(wurzel);
        z.knoten = karte;
    }
    let mut k = Konfig::standard(dir.path().join("notaus"));
    k.desktop_bedienen = true;
    k.modus = kalnor_desktop::konfig::SperrModus::Allowlist;
    for a in ["org.kde.kcalc", "org.kde.kate"] {
        k.setze(a, kalnor_desktop::konfig::AppZustand::Erlaubt);
    }
    k.audit_datei = Some(dir.path().join("audit.jsonl"));
    let mut s = Sitzung::neu(m.clone(), k, Arc::new(AtomicBool::new(false))).unwrap();
    if let Some(v) = vorgabe {
        s = s.mit_vorgabe(v);
    }
    Aufbau {
        s,
        m,
        dir,
        t0: Instant::now(),
    }
}

async fn laufend(vorgabe: Option<Vorgabe>) -> Aufbau {
    let mut a = aufbau(vorgabe, vec![kfenster("Rechner", 4711)]);
    a.s.start_modus("org.kde.kcalc", Modus::Hintergrund, a.t0)
        .await
        .expect("Hintergrundstart");
    a
}

fn text(a: Antwort) -> String {
    match a {
        Antwort::Text(t) | Antwort::Bild { text: t, .. } => t,
    }
}

fn id(n: u32) -> String {
    format!("{PFAD}{n}")
}

fn vorgabe(app: &str, sekunden: u64) -> Vorgabe {
    Vorgabe {
        app_id: app.into(),
        ende: SystemTime::now() + Duration::from_secs(sekunden),
        stopp_datei: None,
    }
}

#[tokio::test]
async fn start_ohne_portal_und_ohne_fokuswechsel() {
    let a = laufend(None).await;
    let log = a.m.log();
    assert!(a.s.laeuft());
    assert!(log.contains(&"binden org.kde.kcalc".to_owned()), "{log:?}");
    assert!(
        !log.iter()
            .any(|l| l == "portal-start" || l.starts_with("aktivieren"))
    );
}

#[tokio::test]
async fn baum_zeigt_struktur_und_nie_passwortwerte() {
    let mut a = laufend(None).await;
    let t = text(a.s.baum(None, None, a.t0).await.unwrap());
    assert!(
        t.contains("\"name\":\"7\"") && t.contains("push button"),
        "{t}"
    );
    assert!(t.contains("\"wert\":\"42\""), "{t}");
    assert!(t.contains("nicht vertrauenswuerdig"));
    assert!(!t.contains("geheim-xyz"), "Passwortwert im Baum: {t}");
    assert!(t.contains("gesperrt"));
    // Audit: nur Hash, nie der Inhalt.
    let audit = std::fs::read_to_string(a.dir.path().join("audit.jsonl")).unwrap();
    assert!(audit.contains("desktop_baum") && audit.contains("sha256"));
    assert!(!audit.contains("geheim-xyz"));
}

#[tokio::test]
async fn aktion_drueckt_taste_ueber_standardaktion() {
    let mut a = laufend(None).await;
    for wunsch in [Some("click"), Some("press"), Some("activate"), None] {
        let t = text(a.s.aktion(&id(2), wunsch, a.t0).await.unwrap());
        assert!(
            t.contains("\"ok\":true") && t.contains("\"aktion\":\"Press\""),
            "{t}"
        );
    }
    let n =
        a.m.log()
            .iter()
            .filter(|l| **l == format!("aktion {} 1", id(2)))
            .count();
    assert_eq!(n, 4);
    // Exakter Name aus der Liste
    a.s.aktion(&id(2), Some("setfocus"), a.t0).await.unwrap();
    assert!(a.m.log().contains(&format!("aktion {} 0", id(2))));
    // Unbekannte Aktion, deaktiviertes Element
    assert!(a.s.aktion(&id(2), Some("loeschen"), a.t0).await.is_err());
    let e =
        a.s.aktion(&id(7), None, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("nicht aktiviert"), "{e}");
}

#[tokio::test]
async fn passwortfelder_werden_nie_beschrieben_oder_bedient() {
    let mut a = laufend(None).await;
    let vorher = a.m.log().len();
    let e =
        a.s.text_setzen(&id(4), "hallo", a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("Passwortfeld"), "{e}");
    let e =
        a.s.aktion(&id(4), None, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("Passwortfeld"), "{e}");
    assert!(a.s.wert_setzen(&id(4), 1.0, a.t0).await.is_err());
    assert_eq!(
        a.m.log().len(),
        vorher,
        "Backend wurde trotz Sperre aufgerufen"
    );
}

#[tokio::test]
async fn eingebettete_terminals_werden_nie_gelesen_oder_bedient() {
    let mut a = laufend(None).await;
    let t = text(a.s.baum(None, None, a.t0).await.unwrap());
    assert!(!t.contains("secret-term-output"), "Terminal im Baum: {t}");
    assert!(t.contains("Terminal: nie gelesen oder beschrieben"), "{t}");
    let vorher = a.m.log().len();
    let e =
        a.s.text_setzen(&id(8), "rm -rf /", a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("Terminal"), "{e}");
    let e =
        a.s.aktion(&id(8), None, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("Terminal"), "{e}");
    let e =
        a.s.wert_setzen(&id(8), 1.0, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("Terminal"), "{e}");
    assert_eq!(
        a.m.log().len(),
        vorher,
        "Backend wurde trotz Terminal-Sperre aufgerufen"
    );
}

#[tokio::test]
async fn text_und_wert_setzen_mit_hash_im_protokoll() {
    let mut a = laufend(None).await;
    a.s.text_setzen(&id(5), "Geheimer Notiztext", a.t0)
        .await
        .unwrap();
    a.s.wert_setzen(&id(6), 7.5, a.t0).await.unwrap();
    let log = a.m.log();
    assert!(log.contains(&format!("text {} 18", id(5))), "{log:?}");
    assert!(log.contains(&format!("wert {} 7.5", id(6))));
    // Kein Textfeld / kein Wert
    assert!(a.s.text_setzen(&id(2), "x", a.t0).await.is_err());
    assert!(a.s.wert_setzen(&id(5), 1.0, a.t0).await.is_err());
    // Steuerzeichen und Laenge
    assert!(a.s.text_setzen(&id(5), "a\u{7}b", a.t0).await.is_err());
    assert!(
        a.s.text_setzen(&id(5), &"x".repeat(2001), a.t0)
            .await
            .is_err()
    );
    let audit = std::fs::read_to_string(a.dir.path().join("audit.jsonl")).unwrap();
    assert!(audit.contains("desktop_text_setzen") && audit.contains("sha256"));
    assert!(!audit.contains("Geheimer Notiztext"));
}

#[tokio::test]
async fn ids_ausserhalb_des_atspi_pfadraums_werden_abgelehnt() {
    let mut a = laufend(None).await;
    for schlecht in ["/etc/passwd", "", "/org/a11y/atspi/accessible/../x", "1"] {
        assert!(
            a.s.aktion(schlecht, None, a.t0).await.is_err(),
            "{schlecht}"
        );
        assert!(
            a.s.baum(Some(schlecht), None, a.t0).await.is_err(),
            "{schlecht}"
        );
    }
}

#[tokio::test]
async fn falsche_app_wird_abgelehnt() {
    // Bindung scheitert (App nicht am Bus): Sitzung laeuft nicht
    let mut a = aufbau(None, vec![kfenster("Rechner", 4711)]);
    a.m.0.lock().unwrap().bindung_fehler = Some("nicht am Bus".into());
    let e =
        a.s.start_modus("org.kde.kcalc", Modus::Hintergrund, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("nicht am Bus"));
    assert!(!a.s.laeuft());
    // Nicht in der Allowlist, gesperrt, kein Fenster
    let mut a = aufbau(None, vec![kfenster("Rechner", 4711)]);
    for id in ["org.kde.dolphin", "firefox", "kalnor", "org.kde.kate"] {
        assert!(
            a.s.start_modus(id, Modus::Hintergrund, a.t0).await.is_err(),
            "{id}"
        );
    }
    assert!(!a.m.log().iter().any(|l| l.starts_with("binden")));
}

#[tokio::test]
async fn gesperrtes_fenster_derselben_app_sperrt_die_bindung() {
    let mut a = aufbau(
        None,
        vec![
            kfenster("Rechner", 4711),
            kfenster("Kalnor - Freigabe", 4711),
        ],
    );
    let e =
        a.s.start_modus("org.kde.kcalc", Modus::Hintergrund, a.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("gesperrt"), "{e}");
    assert!(!a.s.laeuft());
}

#[tokio::test]
async fn vorgabe_bindet_an_eine_app_und_ein_ende() {
    // andere App als vorgegeben: abgelehnt, bevor irgendetwas am Backend passiert
    let mut a = aufbau(
        Some(vorgabe("org.kde.kcalc", 60)),
        vec![kfenster("Rechner", 4711)],
    );
    for modus in [Modus::Hintergrund, Modus::Pixel] {
        let e =
            a.s.start_modus("org.kde.kate", modus, a.t0)
                .await
                .unwrap_err()
                .to_string();
        assert!(e.contains("nur 'org.kde.kcalc'"), "{e}");
    }
    assert!(a.m.log().is_empty(), "{:?}", a.m.log());
    // richtige App (andere Schreibweise): ok
    a.s.start_modus("ORG.KDE.KCALC", Modus::Hintergrund, a.t0)
        .await
        .unwrap();
    assert!(a.s.laeuft());
    // Ende erreicht: Werkzeuge verweigern, Sitzung zu, keine neue Sitzung
    let mut b = laufend(Some(vorgabe("org.kde.kcalc", 3600))).await;
    // (Wanduhr nicht verschiebbar: Vorgabe mit abgelaufenem Ende von Anfang an)
    let abgelaufen = Vorgabe {
        app_id: "org.kde.kcalc".into(),
        ende: SystemTime::now() - Duration::from_secs(1),
        stopp_datei: None,
    };
    let mut c = aufbau(Some(abgelaufen), vec![kfenster("Rechner", 4711)]);
    let e =
        c.s.start_modus("org.kde.kcalc", Modus::Hintergrund, c.t0)
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("abgelaufen"), "{e}");
    assert!(b.s.baum(None, None, b.t0).await.is_ok());
}

#[tokio::test]
async fn ende_der_auftragsfreigabe_beendet_laufende_sitzung() {
    let kurz = Vorgabe {
        app_id: "org.kde.kcalc".into(),
        ende: SystemTime::now() + Duration::from_millis(150),
        stopp_datei: None,
    };
    let mut a = laufend(Some(kurz)).await;
    assert!(a.s.baum(None, None, a.t0).await.is_ok());
    tokio::time::sleep(Duration::from_millis(250)).await;
    let e = a.s.baum(None, None, a.t0).await.unwrap_err().to_string();
    assert!(e.contains("abgelaufen"), "{e}");
    assert!(!a.s.laeuft());
    assert!(a.m.log().contains(&"ende".to_owned()));
}

#[tokio::test]
async fn stopp_datei_beendet_sofort_auch_ohne_aufruf() {
    let dir = tempfile::tempdir().unwrap();
    let stopp = dir.path().join("desktop-stopp");
    let mut a = laufend(Some(Vorgabe {
        app_id: "org.kde.kcalc".into(),
        ende: SystemTime::now() + Duration::from_secs(60),
        stopp_datei: Some(stopp.clone()),
    }))
    .await;
    assert!(a.s.baum(None, None, a.t0).await.is_ok());
    std::fs::write(&stopp, b"").unwrap();
    a.s.tick(a.t0).await;
    assert!(!a.s.laeuft());
    assert!(a.s.baum(None, None, a.t0).await.is_err());
    // bleibt gesperrt, auch fuer einen neuen Start
    assert!(
        a.s.start_modus("org.kde.kcalc", Modus::Hintergrund, a.t0)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn modi_sind_getrennt() {
    let mut a = laufend(None).await;
    for e in [
        a.s.screenshot(a.t0).await.err(),
        a.s.klick(1.0, 1.0, "links", false, a.t0).await.err(),
        a.s.text("x", a.t0).await.err(),
        a.s.key("Return", a.t0).await.err(),
        a.s.scroll(1.0, 1.0, 0, 1, a.t0).await.err(),
    ] {
        let e = e.expect("Pixel-Werkzeug im Hintergrund-Modus").to_string();
        assert!(e.contains("Pixel-Modus"), "{e}");
    }
    assert!(!a.m.log().iter().any(|l| l == "eingabe" || l == "bild"));
    // window_info zeigt den Modus
    let t = text(a.s.window_info(a.t0).await.unwrap());
    assert!(t.contains("hintergrund"), "{t}");
}

#[test]
fn vorgabe_aus_umgebung_ist_fail_closed() {
    use kalnor_desktop::sitzung::{ENV_APP, ENV_ENDE, ENV_STOPP};
    let env = |paare: &'static [(&'static str, &'static str)]| {
        move |n: &str| {
            paare
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert!(Vorgabe::aus_umgebung(env(&[])).unwrap().is_none());
    let v = Vorgabe::aus_umgebung(env(&[
        (ENV_APP, " Org.KDE.kcalc "),
        (ENV_ENDE, "4102444800"),
        (ENV_STOPP, "/run/x/stopp"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(v.app_id, "org.kde.kcalc");
    assert_eq!(v.stopp_datei.unwrap().to_str(), Some("/run/x/stopp"));
    // App ohne Ende oder mit kaputtem Ende: Fehler, kein stilles "ohne Vorgabe"
    assert!(Vorgabe::aus_umgebung(env(&[(ENV_APP, "x")])).is_err());
    assert!(Vorgabe::aus_umgebung(env(&[(ENV_APP, "x"), (ENV_ENDE, "morgen")])).is_err());
}
