//! Einheitstests der Sicherheitspruefungen mit einem Mock-Backend.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_desktop::fehler::{Ergebnis, fehler};
use kalnor_desktop::fenster::Fenster;
use kalnor_desktop::konfig::Konfig;
use kalnor_desktop::sitzung::{Achse, Antwort, Backend, Frame, Quelle, Sitzung, Strom};

#[derive(Default)]
struct Z {
    fenster: Vec<Fenster>,
    log: Vec<String>,
    /// Nach der ersten Zeiger-/Taste-Eingabe wechselt die Fensterliste hierauf.
    wechsel: Option<Vec<Fenster>>,
    strom: Option<Strom>,
    /// Pixelgroesse des Mock-Frames (Standard 100x50).
    frame: Option<(usize, usize)>,
    /// Verhalten von `aktivieren` (Standard: wirkt wie KWin).
    aktivierung: Aktivierung,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Aktivierung {
    /// Das Fenster mit der UUID wird aktiv, alle anderen nicht.
    #[default]
    Wirkt,
    /// Aufruf ok, aber der Fokus bleibt wo er ist.
    Wirkungslos,
}

#[derive(Clone, Default)]
struct Mock(Arc<Mutex<Z>>);

impl Mock {
    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().log.clone()
    }
    fn eingaben(&self) -> usize {
        self.log()
            .iter()
            .filter(|l| {
                l.starts_with("zeiger")
                    || l.starts_with("knopf")
                    || l.starts_with("taste")
                    || l.starts_with("rad")
            })
            .count()
    }
    fn notiere(&self, s: String) {
        let mut z = self.0.lock().unwrap();
        z.log.push(s);
        if let Some(w) = z.wechsel.take() {
            z.fenster = w;
        }
    }
}

impl Backend for Mock {
    async fn start(&mut self) -> Ergebnis<Strom> {
        self.0.lock().unwrap().log.push("start".into());
        self.0
            .lock()
            .unwrap()
            .strom
            .ok_or_else(|| fehler("abgelehnt"))
    }
    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        Ok(self.0.lock().unwrap().fenster.clone())
    }
    async fn aktivieren(&mut self, uuid: &str) -> Ergebnis<()> {
        let mut z = self.0.lock().unwrap();
        z.log.push(format!("aktivieren {uuid}"));
        if z.aktivierung == Aktivierung::Wirkt {
            for f in &mut z.fenster {
                f.aktiv = f.uuid == uuid;
            }
        }
        Ok(())
    }
    async fn bild(&mut self) -> Ergebnis<Frame> {
        let (b, h) = self.0.lock().unwrap().frame.unwrap_or((100, 50));
        // Pixel kodieren ihre Position: R = x mod 256, G = y mod 256.
        let rgba = (0..h)
            .flat_map(|y| (0..b).flat_map(move |x| [(x % 256) as u8, (y % 256) as u8, 7, 255]))
            .collect();
        Ok(Frame {
            rgba,
            breite: b,
            hoehe: h,
        })
    }
    async fn zeiger(&mut self, x: f64, y: f64) -> Ergebnis<()> {
        self.notiere(format!("zeiger {x} {y}"));
        Ok(())
    }
    async fn knopf(&mut self, c: i32, g: bool) -> Ergebnis<()> {
        self.notiere(format!("knopf {c} {g}"));
        Ok(())
    }
    async fn taste(&mut self, s: i32, g: bool) -> Ergebnis<()> {
        self.notiere(format!("taste {s} {g}"));
        Ok(())
    }
    async fn rad(&mut self, _a: Achse, s: i32) -> Ergebnis<()> {
        self.notiere(format!("rad {s}"));
        Ok(())
    }
    async fn ende(&mut self) {
        self.0.lock().unwrap().log.push("ende".into());
    }
}

fn fenster(klasse: &str, titel: &str, aktiv: bool) -> Fenster {
    Fenster {
        uuid: format!("u-{klasse}"),
        klasse: klasse.into(),
        desktop: String::new(),
        titel: titel.into(),
        x: 0.0,
        y: 0.0,
        b: 200.0,
        h: 100.0,
        aktiv,
        minimiert: false,
        pid: 0,
    }
}

fn konfig(dir: &std::path::Path, allow: &[&str]) -> Konfig {
    let mut k = Konfig::standard(dir.join("notaus"));
    k.desktop_bedienen = true;
    k.modus = kalnor_desktop::konfig::SperrModus::Allowlist;
    for a in allow {
        k.setze(a, kalnor_desktop::konfig::AppZustand::Erlaubt);
    }
    k
}

struct Aufbau {
    s: Sitzung<Mock>,
    m: Mock,
    dir: tempfile::TempDir,
    t0: Instant,
}

async fn gestartet(allow: &[&str], fenster_liste: Vec<Fenster>) -> Aufbau {
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    {
        let mut z = m.0.lock().unwrap();
        z.fenster = fenster_liste;
        z.strom = Some(Strom::fenster(200.0, 100.0));
    }
    let mut s = Sitzung::neu(
        m.clone(),
        konfig(dir.path(), allow),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let t0 = Instant::now();
    s.start("org.kde.kcalc", t0).await.expect("start");
    Aufbau { s, m, dir, t0 }
}

fn text(a: Antwort) -> String {
    match a {
        Antwort::Text(t) | Antwort::Bild { text: t, .. } => t,
    }
}

#[test]
fn einschalter_aus_verhindert_den_start() {
    let dir = tempfile::tempdir().unwrap();
    let k = Konfig::standard(dir.path().join("n"));
    assert!(!k.desktop_bedienen);
    let r = Sitzung::neu(Mock::default(), k, Arc::new(AtomicBool::new(false)));
    assert!(r.is_err());
}

#[tokio::test]
async fn start_verlangt_allowlist_und_beachtet_sperrliste() {
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    m.0.lock().unwrap().strom = Some(Strom::fenster(200.0, 100.0));
    // leere Allowlist: alles gesperrt
    let mut s = Sitzung::neu(
        m.clone(),
        konfig(dir.path(), &[]),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert!(s.start("org.kde.kcalc", Instant::now()).await.is_err());
    // Sperrliste schlaegt Allowlist
    let mut s = Sitzung::neu(
        m.clone(),
        konfig(dir.path(), &["kalnor", "kwalletd6"]),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    for id in ["firefox", "Kalnor", "kwalletd6", "pinentry-qt"] {
        let e = s.start(id, Instant::now()).await.err().unwrap().to_string();
        assert!(
            e.contains("blocked") || e.contains("Allowlist"),
            "{id}: {e}"
        );
    }
    assert!(
        !m.log().contains(&"start".to_owned()),
        "Portal darf nie angefragt werden"
    );
}

#[tokio::test]
async fn falsches_fenster_im_dialog_bricht_ab() {
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    {
        let mut z = m.0.lock().unwrap();
        // Der Mensch haette ein 400x100-Fenster gewaehlt; kcalc hat 200x100 (Seitenverhaeltnis 2 vs 4).
        z.fenster = vec![fenster("org.kde.kcalc", "Rechner", true)];
        z.strom = Some(Strom::fenster(400.0, 100.0));
    }
    let mut s = Sitzung::neu(
        m.clone(),
        konfig(dir.path(), &["org.kde.kcalc"]),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert!(s.start("org.kde.kcalc", Instant::now()).await.is_err());
    assert!(!s.laeuft());
    assert!(m.log().contains(&"ende".to_owned()));
}

#[tokio::test]
async fn eingabe_nur_bei_aktivem_freigegebenem_fenster() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    let ok = a.s.klick(10.0, 10.0, "links", false, a.t0).await;
    assert!(ok.is_ok(), "{:?}", ok.err());
    let davor = a.m.eingaben();
    assert!(davor >= 3);

    // anderes Fenster aktiv, Aktivierung bleibt ohne Wirkung
    a.m.0.lock().unwrap().aktivierung = Aktivierung::Wirkungslos;
    a.m.0.lock().unwrap().fenster = vec![
        fenster("org.kde.kcalc", "Rechner", false),
        fenster("org.kde.kate", "Notizen", true),
    ];
    for r in [
        a.s.klick(10.0, 10.0, "links", false, a.t0).await,
        a.s.text("hallo", a.t0).await,
        a.s.key("ctrl+s", a.t0).await,
        a.s.scroll(5.0, 5.0, 0, 3, a.t0).await,
    ] {
        let e = r.expect_err("muss scheitern").to_string();
        assert!(e.contains("Could not bring window to front"), "{e}");
    }
    assert!(
        a.s.laeuft(),
        "Sitzung lebt trotz fehlgeschlagener Aktivierung"
    );
    assert_eq!(a.m.eingaben(), davor, "keine Eingabe in fremdem Fenster");
}

#[tokio::test]
async fn gesperrtes_aktives_fenster_verwirft_eingabe() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    let davor = a.m.eingaben();
    // Kalnor-Titel in einem Fenster der freigegebenen App
    a.m.0.lock().unwrap().fenster = vec![fenster("org.kde.kcalc", "Kalnor - Freigabe", true)];
    assert!(a.s.klick(1.0, 1.0, "links", false, a.t0).await.is_err());
    // Polkit-Dialog hat Fokus (Aktivierung wirkungslos)
    a.m.0.lock().unwrap().aktivierung = Aktivierung::Wirkungslos;
    a.m.0.lock().unwrap().fenster = vec![
        fenster("org.kde.kcalc", "Rechner", false),
        fenster(
            "polkit-kde-authentication-agent-1",
            "Authentifizierung",
            true,
        ),
    ];
    let e = a.s.text("passwort", a.t0).await.err().unwrap().to_string();
    assert!(e.contains("Could not bring window to front"), "{e}");
    // kein aktives Fenster
    a.m.0.lock().unwrap().fenster = vec![fenster("org.kde.kcalc", "Rechner", false)];
    assert!(a.s.key("Return", a.t0).await.is_err());
    assert_eq!(a.m.eingaben(), davor);
}

#[tokio::test]
async fn koordinaten_ausserhalb_werden_abgelehnt_und_skaliert() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    let davor = a.m.eingaben();
    for (x, y) in [(-1.0, 5.0), (200.0, 5.0), (5.0, 100.0), (f64::NAN, 1.0)] {
        assert!(
            a.s.klick(x, y, "links", false, a.t0).await.is_err(),
            "{x},{y}"
        );
    }
    assert_eq!(a.m.eingaben(), davor);
    // Nach einem Foto (100x50) liegen Koordinaten in Bildpixeln, Strom ist 200x100.
    let Antwort::Bild { png, .. } = a.s.screenshot(a.t0).await.unwrap() else {
        panic!("Bild erwartet")
    };
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    a.s.klick(50.0, 25.0, "links", false, a.t0).await.unwrap();
    assert!(
        a.m.log().contains(&"zeiger 100 50".to_owned()),
        "{:?}",
        a.m.log()
    );
    assert!(a.s.klick(100.0, 25.0, "links", false, a.t0).await.is_err());
}

#[tokio::test]
async fn fokuswechsel_waehrend_der_eingabe_beendet_die_sitzung() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    a.m.0.lock().unwrap().wechsel = Some(vec![
        fenster("org.kde.kcalc", "Rechner", false),
        fenster("org.kde.kate", "x", true),
    ]);
    let e =
        a.s.klick(5.0, 5.0, "links", false, a.t0)
            .await
            .err()
            .unwrap()
            .to_string();
    assert!(e.contains("session ended"), "{e}");
    assert!(!a.s.laeuft());
    assert!(a.m.log().contains(&"ende".to_owned()));
}

#[tokio::test]
async fn zeitlimit_und_leerlauf_beenden_die_sitzung() {
    // Zeitlimit 600 s
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    let mut jetzt = a.t0;
    for _ in 0..11 {
        jetzt += Duration::from_secs(50); // Leerlauf (60 s) wird nie ueberschritten
        a.s.window_info(jetzt).await.expect("innerhalb der Frist");
    }
    jetzt += Duration::from_secs(51); // 601 s gesamt
    let e = a.s.window_info(jetzt).await.err().unwrap().to_string();
    assert!(e.contains("Time limit"), "{e}");
    assert!(!a.s.laeuft());

    // Leerlauf 60 s
    let mut b = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    let e =
        b.s.klick(1.0, 1.0, "links", false, b.t0 + Duration::from_secs(61))
            .await
            .err()
            .unwrap()
            .to_string();
    assert!(e.contains("Idle timeout"), "{e}");
    assert_eq!(b.m.eingaben(), 0);

    // tick ohne Aufruf
    let mut c = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    c.s.tick(c.t0 + Duration::from_secs(61)).await;
    assert!(!c.s.laeuft());
}

#[tokio::test]
async fn notaus_datei_beendet_sofort_und_sperrt() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    std::fs::write(a.dir.path().join("notaus"), "").unwrap();
    a.s.tick(a.t0).await;
    assert!(!a.s.laeuft());
    assert!(a.m.log().contains(&"ende".to_owned()));
    assert!(
        a.s.start("org.kde.kcalc", a.t0).await.is_err(),
        "Start bleibt gesperrt"
    );
    assert!(a.s.klick(1.0, 1.0, "links", false, a.t0).await.is_err());
}

#[tokio::test]
async fn protokoll_enthaelt_nur_hashes_und_scheitert_geschlossen() {
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    {
        let mut z = m.0.lock().unwrap();
        z.fenster = vec![fenster("org.kde.kcalc", "Rechner", true)];
        z.strom = Some(Strom::fenster(200.0, 100.0));
    }
    let mut k = konfig(dir.path(), &["org.kde.kcalc"]);
    let audit = dir.path().join("audit.jsonl");
    k.audit_datei = Some(audit.clone());
    let mut s = Sitzung::neu(m.clone(), k, Arc::new(AtomicBool::new(false))).unwrap();
    let t0 = Instant::now();
    s.start("org.kde.kcalc", t0).await.unwrap();
    s.text("geheimes-wort", t0).await.unwrap();
    let Antwort::Bild { .. } = s.screenshot(t0).await.unwrap() else {
        panic!()
    };
    let log = std::fs::read_to_string(&audit).unwrap();
    assert!(!log.contains("geheimes-wort"), "{log}");
    assert!(
        log.contains("\"zeichen\":13") && log.contains("sha256"),
        "{log}"
    );
    // Protokoll nicht schreibbar -> keine Eingabe
    std::fs::remove_file(&audit).unwrap();
    std::fs::create_dir(&audit).unwrap();
    let davor = m.eingaben();
    assert!(s.text("x", t0).await.is_err());
    assert_eq!(m.eingaben(), davor);
}

#[tokio::test]
async fn text_und_tasten_werden_validiert() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    assert!(a.s.text("", a.t0).await.is_err());
    assert!(a.s.text(&"a".repeat(501), a.t0).await.is_err());
    assert!(a.s.text("\u{1b}[31m", a.t0).await.is_err());
    assert!(a.s.key("super+l", a.t0).await.is_err());
    assert!(a.s.key("ctrl+alt+delete", a.t0).await.is_err());
    assert!(a.s.scroll(1.0, 1.0, 99, 0, a.t0).await.is_err());
    assert_eq!(a.m.eingaben(), 0);
    let t = text(a.s.key("ctrl+s", a.t0).await.unwrap());
    assert!(t.contains("ctrl+s"));
    // Modifier wurden gedrueckt und wieder losgelassen
    let log = a.m.log();
    assert!(
        log.contains(&"taste 65507 true".to_owned())
            && log.contains(&"taste 65507 false".to_owned())
    );
}

// --- Monitorquelle (KDE gibt einen Bildschirm frei) -----------------------

fn fg(uuid: &str, aktiv: bool, geo: (f64, f64, f64, f64)) -> Fenster {
    Fenster {
        uuid: uuid.into(),
        klasse: "org.kde.kcalc".into(),
        desktop: String::new(),
        titel: "Rechner".into(),
        x: geo.0,
        y: geo.1,
        b: geo.2,
        h: geo.3,
        aktiv,
        minimiert: false,
        pid: 0,
    }
}

/// Monitor bei (1920,0), logisch 1920x1080, Frame `skala` mal so gross.
fn monitor_aufbau(liste: Vec<Fenster>, skala: usize) -> (Sitzung<Mock>, Mock, Instant) {
    let m = Mock::default();
    {
        let mut z = m.0.lock().unwrap();
        z.fenster = liste;
        z.frame = Some((1920 * skala, 1080 * skala));
        z.strom = Some(Strom {
            breite: 1920.0,
            hoehe: 1080.0,
            quelle: Quelle::Monitor { x: 1920.0, y: 0.0 },
        });
    }
    let s = Sitzung::neu(
        m.clone(),
        konfig(
            std::path::Path::new("/nonexistent-kalnor-test"),
            &["org.kde.kcalc"],
        ),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    (s, m, Instant::now())
}

fn dekodiert(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut buf).unwrap();
    (i.width, i.height, buf)
}

#[tokio::test]
async fn monitor_zuschnitt_und_klick_umrechnung_bei_skalierung_1_und_2() {
    for skala in [1usize, 2] {
        let (mut s, m, t0) =
            monitor_aufbau(vec![fg("w1", true, (2020.0, 100.0, 400.0, 300.0))], skala);
        s.start("org.kde.kcalc", t0).await.expect("start");
        let Antwort::Bild { png, .. } = s.screenshot(t0).await.unwrap() else {
            panic!("Bild erwartet")
        };
        let (b, h, px) = dekodiert(&png);
        assert_eq!(
            (b as usize, h as usize),
            (400 * skala, 300 * skala),
            "skala {skala}"
        );
        // Fenster-Offset im Monitor: (100,100) logisch -> 100*skala Pixel
        let off = (100 * skala % 256) as u8;
        assert_eq!(
            (px[0], px[1]),
            (off, off),
            "oberste linke Ecke, skala {skala}"
        );
        let letzte = px.len() - 4;
        let ende = ((100 + 400) * skala - 1) % 256;
        assert_eq!(px[letzte] as usize, ende, "rechte Ecke, skala {skala}");
        // Klick in Fotopixeln: Mitte des Fensters -> Stromkoordinaten (logisch)
        let (kx, ky) = ((200 * skala) as f64, (150 * skala) as f64);
        s.klick(kx, ky, "links", false, t0).await.unwrap();
        // Fenster (100,100)+Mitte (200,150) = (300,250), Monitor-relativ, logisch
        assert!(
            m.log().contains(&"zeiger 300 250".to_owned()),
            "{:?}",
            m.log()
        );
        // ausserhalb des Fotos abgelehnt
        assert!(
            s.klick((400 * skala) as f64, 10.0, "links", false, t0)
                .await
                .is_err()
        );
        assert!(s.laeuft());
    }
}

#[tokio::test]
async fn monitor_verschobenes_fenster_bricht_ab() {
    let (mut s, m, t0) = monitor_aufbau(vec![fg("w1", true, (2020.0, 100.0, 400.0, 300.0))], 1);
    s.start("org.kde.kcalc", t0).await.unwrap();
    m.0.lock().unwrap().fenster = vec![fg("w1", true, (2030.0, 100.0, 400.0, 300.0))];
    let e = s
        .klick(5.0, 5.0, "links", false, t0)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("moved or resized"), "{e}");
    assert!(!s.laeuft());
    assert_eq!(m.eingaben(), 0);
    // Groesse geaendert, nach Neustart: auch beim Foto
    m.0.lock().unwrap().fenster = vec![fg("w1", true, (2020.0, 100.0, 400.0, 300.0))];
    s.start("org.kde.kcalc", t0).await.unwrap();
    m.0.lock().unwrap().fenster = vec![fg("w1", true, (2020.0, 100.0, 500.0, 300.0))];
    assert!(s.screenshot(t0).await.is_err());
    assert!(!s.laeuft());
}

#[tokio::test]
async fn monitor_inaktiv_minimiert_oder_geschlossen_bricht_ab() {
    let geo = (2020.0, 100.0, 400.0, 300.0);
    for fall in 0..3 {
        let (mut s, m, t0) = monitor_aufbau(vec![fg("w1", true, geo)], 1);
        s.start("org.kde.kcalc", t0).await.unwrap();
        m.0.lock().unwrap().fenster = match fall {
            0 => {
                // Aktivierung wirkungslos und Fenster verschoben
                let mut f = fg("w1", false, geo);
                f.x += 50.0;
                vec![f]
            }
            1 => {
                let mut f = fg("w1", true, geo);
                f.minimiert = true;
                vec![f]
            }
            _ => vec![],
        };
        assert!(s.text("x", t0).await.is_err(), "fall {fall}");
        assert!(!s.laeuft(), "fall {fall}");
        assert_eq!(m.eingaben(), 0, "fall {fall}");
    }
}

#[tokio::test]
async fn monitor_fenster_nicht_vollstaendig_auf_dem_monitor_bricht_ab() {
    // ragt rechts ueber den Monitor (1920..3840) hinaus
    let (mut s, m, t0) = monitor_aufbau(vec![fg("w1", true, (3700.0, 100.0, 400.0, 300.0))], 1);
    let e = s
        .start("org.kde.kcalc", t0)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("not fully within"), "{e}");
    assert!(!s.laeuft() && m.log().contains(&"ende".to_owned()));
    // liegt auf dem anderen Monitor (links)
    let (mut s, _m, t0) = monitor_aufbau(vec![fg("w1", true, (100.0, 100.0, 400.0, 300.0))], 1);
    assert!(s.start("org.kde.kcalc", t0).await.is_err());
}

#[tokio::test]
async fn monitor_mehrere_fenster_brauchen_ein_aktives() {
    let zwei = |a1: bool, a2: bool| {
        vec![
            fg("w1", a1, (2020.0, 100.0, 400.0, 300.0)),
            fg("w2", a2, (2500.0, 100.0, 400.0, 300.0)),
        ]
    };
    let (mut s, m, t0) = monitor_aufbau(zwei(false, false), 1);
    let e = s
        .start("org.kde.kcalc", t0)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        e.contains("Multiple windows") && e.contains("activate"),
        "{e}"
    );
    assert!(!s.laeuft() && m.log().contains(&"ende".to_owned()));
    // aktives wird gebunden
    let (mut s, m, t0) = monitor_aufbau(zwei(false, true), 1);
    s.start("org.kde.kcalc", t0).await.unwrap();
    s.klick(0.0, 0.0, "links", false, t0).await.unwrap();
    // w2 liegt bei x=2500-1920=580 im Monitor
    assert!(
        m.log().contains(&"zeiger 580 100".to_owned()),
        "{:?}",
        m.log()
    );
}

// --- Fenster nach vorn vor jeder Aktion ------------------------------------

fn kalnor_vorn() -> Vec<Fenster> {
    let mut kalnor = fenster("kalnor", "Kalnor", true);
    kalnor.uuid = "u-kalnor".into();
    vec![fenster("org.kde.kcalc", "Rechner", false), kalnor]
}

#[tokio::test]
async fn kalnor_aktiv_server_aktiviert_kcalc_und_klick_geht_durch() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    a.m.0.lock().unwrap().fenster = kalnor_vorn();
    a.s.klick(10.0, 10.0, "links", false, a.t0).await.unwrap();
    let log = a.m.log();
    let akt = log.iter().position(|l| l == "aktivieren u-org.kde.kcalc");
    let ein = log.iter().position(|l| l.starts_with("zeiger"));
    assert!(akt.is_some() && akt < ein, "{log:?}");
    // Kalnor wird nie aktiviert
    assert!(!log.iter().any(|l| l.contains("u-kalnor")));
    // Auch bei Taste, Text und Scroll
    for i in 0..3 {
        a.m.0.lock().unwrap().fenster = kalnor_vorn();
        match i {
            0 => a.s.key("Return", a.t0).await,
            1 => a.s.text("ab", a.t0).await,
            _ => a.s.scroll(5.0, 5.0, 0, 1, a.t0).await,
        }
        .unwrap();
    }
    assert!(a.s.laeuft());
}

#[tokio::test]
async fn aktivierung_scheitert_fehler_ohne_eingabe_sitzung_lebt() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    {
        let mut z = a.m.0.lock().unwrap();
        z.fenster = kalnor_vorn();
        z.aktivierung = Aktivierung::Wirkungslos;
    }
    let davor = a.m.eingaben();
    let e =
        a.s.klick(10.0, 10.0, "links", false, a.t0)
            .await
            .err()
            .unwrap()
            .to_string();
    assert!(
        e.contains("Could not bring window to front") && e.contains("session remains active"),
        "{e}"
    );
    assert!(a.s.laeuft());
    assert_eq!(a.m.eingaben(), davor);
    // Mensch holt das Fenster selbst nach vorn: weiter geht es
    a.m.0.lock().unwrap().fenster = vec![fenster("org.kde.kcalc", "Rechner", true)];
    a.s.klick(10.0, 10.0, "links", false, a.t0).await.unwrap();
}

#[tokio::test]
async fn minimiert_beendet_statt_zu_aktivieren() {
    let geo = (2020.0, 100.0, 400.0, 300.0);
    let (mut s, m, t0) = monitor_aufbau(vec![fg("w1", true, geo)], 1);
    s.start("org.kde.kcalc", t0).await.unwrap();
    let mut f = fg("w1", false, geo);
    f.minimiert = true;
    m.0.lock().unwrap().fenster = vec![f];
    let e = s
        .klick(1.0, 1.0, "links", false, t0)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        e.contains("minimized") && e.contains("session ended"),
        "{e}"
    );
    assert!(!s.laeuft());
    assert!(!m.log().iter().any(|l| l.starts_with("aktivieren")));
    assert_eq!(m.eingaben(), 0);
}

#[tokio::test]
async fn gesperrtes_gebundenes_fenster_wird_nie_aktiviert() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    // Titel des gebundenen Fensters wird zu einem gesperrten (Kalnor)
    let mut f = fenster("org.kde.kcalc", "Kalnor - Freigabe", false);
    f.uuid = "u-org.kde.kcalc".into();
    a.m.0.lock().unwrap().fenster = vec![f];
    let e =
        a.s.klick(1.0, 1.0, "links", false, a.t0)
            .await
            .err()
            .unwrap()
            .to_string();
    assert!(e.contains("blocked"), "{e}");
    assert!(!a.m.log().iter().any(|l| l.starts_with("aktivieren")));
    assert_eq!(a.m.eingaben(), 0);
}

#[tokio::test]
async fn fokuswechsel_waehrend_type_beendet_nach_aktivierung() {
    let mut a = gestartet(
        &["org.kde.kcalc"],
        vec![fenster("org.kde.kcalc", "Rechner", true)],
    )
    .await;
    {
        let mut z = a.m.0.lock().unwrap();
        z.fenster = kalnor_vorn();
        // Nach der ersten Taste uebernimmt ein fremdes Fenster den Fokus.
        z.wechsel = Some(vec![
            fenster("org.kde.kcalc", "Rechner", false),
            fenster("org.kde.kate", "x", true),
        ]);
    }
    let langer_text = "a".repeat(45);
    let e =
        a.s.text(&langer_text, a.t0)
            .await
            .err()
            .unwrap()
            .to_string();
    assert!(
        e.contains("no longer active") || e.contains("does not belong"),
        "{e}"
    );
    assert!(!a.s.laeuft());
    // Hoechstens ein Chunk (20 Zeichen = 40 Tasten-Ereignisse) wurde getippt.
    assert!(a.m.eingaben() <= 40, "{}", a.m.eingaben());
}

#[tokio::test]
async fn monitor_screenshot_holt_fenster_vor_dem_grab() {
    let geo = (2020.0, 100.0, 400.0, 300.0);
    let (mut s, m, t0) = monitor_aufbau(vec![fg("w1", true, geo)], 1);
    s.start("org.kde.kcalc", t0).await.unwrap();
    m.0.lock().unwrap().fenster = vec![fg("w1", false, geo)];
    s.screenshot(t0).await.unwrap();
    assert!(
        m.log().contains(&"aktivieren w1".to_owned()),
        "{:?}",
        m.log()
    );
    assert!(s.laeuft());
}

#[tokio::test]
async fn modus_sperrliste_startet_jede_nicht_gesperrte_app() {
    use kalnor_desktop::konfig::SperrModus;
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    m.0.lock().unwrap().strom = Some(Strom::fenster(200.0, 100.0));
    let mut k = konfig(dir.path(), &[]);
    k.modus = SperrModus::Sperrliste;
    k.setze("org.kde.kate", kalnor_desktop::konfig::AppZustand::Gesperrt);
    let mut s = Sitzung::neu(m.clone(), k, Arc::new(AtomicBool::new(false))).unwrap();
    // feste, Vorgabe- und eigene Sperre greifen vor jedem Portalaufruf
    for id in [
        "kwalletd6",
        "konsole",
        "firefox",
        "signal-desktop",
        "org.kde.kate",
    ] {
        let e = s.start(id, Instant::now()).await.err().unwrap().to_string();
        assert!(e.contains("blocked"), "{id}: {e}");
    }
    assert!(
        !m.log().contains(&"start".to_owned()),
        "Portal nie angefragt"
    );
    // nicht gesperrt und nicht in einer Liste: wird gestartet (Fensterliste des Mocks entscheidet danach)
    let e = s.start("org.kde.kcalc", Instant::now()).await;
    assert!(
        e.is_ok() || !e.err().unwrap().to_string().contains("Allowlist"),
        "kein Allowlist-Fehler im Modus sperrliste"
    );
}

#[tokio::test]
async fn vorgabe_freigeben_hebt_nur_die_vorgabe_auf() {
    use kalnor_desktop::konfig::SperrModus;
    let dir = tempfile::tempdir().unwrap();
    let m = Mock::default();
    m.0.lock().unwrap().strom = Some(Strom::fenster(200.0, 100.0));
    let mut k = konfig(dir.path(), &[]);
    k.modus = SperrModus::Sperrliste;
    k.setze(
        "signal-desktop",
        kalnor_desktop::konfig::AppZustand::Erlaubt,
    );
    k.setze("konsole", kalnor_desktop::konfig::AppZustand::Erlaubt);
    let mut s = Sitzung::neu(m.clone(), k, Arc::new(AtomicBool::new(false))).unwrap();
    let e = s
        .start("konsole", Instant::now())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("blocked") && e.contains("always blocked"), "{e}");
    let e = s
        .start("firefox", Instant::now())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("blocked"), "{e}");
    let e = s.start("signal-desktop", Instant::now()).await;
    assert!(
        e.is_ok() || !e.err().unwrap().to_string().contains("blocked"),
        "freigegebene Vorgabe ist nicht mehr gesperrt"
    );
}
