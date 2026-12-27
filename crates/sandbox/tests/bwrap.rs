//! Integrationstest mit echtem `/usr/bin/bwrap`.

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kalnor_sandbox::{Haertung, LeseSandbox, SECCOMP_FD, SeccompDatei};

const BWRAP: &str = "/usr/bin/bwrap";

struct Umgebung {
    _t: tempfile::TempDir,
    home: PathBuf,
    arbeit: PathBuf,
}

fn umgebung() -> Option<Umgebung> {
    if !Path::new(BWRAP).exists() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return None;
    }
    let t = tempfile::tempdir().unwrap();
    let wurzel = fs::canonicalize(t.path()).unwrap();
    let home = wurzel.join("home");
    let arbeit = wurzel.join("arbeit");
    fs::create_dir_all(home.join(".ssh")).unwrap();
    fs::create_dir_all(home.join("privat")).unwrap();
    fs::create_dir_all(&arbeit).unwrap();
    fs::write(home.join(".ssh/id_test"), "GEHEIM-SSH").unwrap();
    fs::write(home.join("privat/marker.txt"), "GEHEIM-MARKER").unwrap();
    fs::write(arbeit.join("datei.txt"), "OFFEN").unwrap();
    Some(Umgebung {
        _t: t,
        home,
        arbeit,
    })
}

fn sandbox(u: &Umgebung, schreibbar: bool, netz: bool) -> LeseSandbox {
    LeseSandbox {
        home: u.home.clone(),
        arbeitsverzeichnis: u.arbeit.clone(),
        arbeitsverzeichnis_schreibbar: schreibbar,
        nur_lesen: vec![],
        lesen_schreiben: vec![],
        verboten: vec![],
        netz,
        overlay_oben: None,
        overlay_arbeit: None,
        etc_schmal: false,
        arbeitsverzeichnis_leer: false,
        abbildungen: Vec::new(),
        abbildungen_ro: Vec::new(),
        arbeitsverzeichnis_quelle: None,
        arbeitsverzeichnis_ro: Vec::new(),
        ausblenden: Vec::new(),
        toolchain: Vec::new(),
    }
}

fn lauf(sb: &LeseSandbox, programm: &str, args: &[OsString]) -> Output {
    let a = sb.bwrap_argumente(Path::new(programm), args).unwrap();
    Command::new(BWRAP).args(a).output().unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn arbeitsverzeichnis_ist_lesbar() {
    let Some(u) = umgebung() else { return };
    let o = lauf(
        &sandbox(&u, false, false),
        "/usr/bin/cat",
        &["datei.txt".into()],
    );
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "OFFEN");
}

#[test]
fn geheimnisse_sind_unsichtbar() {
    let Some(u) = umgebung() else { return };
    for p in [
        u.home.join(".ssh/id_test"),
        u.home.join("privat/marker.txt"),
    ] {
        let o = lauf(&sandbox(&u, false, false), "/usr/bin/cat", &[p.into()]);
        assert!(!o.status.success());
        let t = text(&o);
        assert!(!t.contains("GEHEIM"), "{t}");
    }
}

#[test]
fn schreiben_nur_wenn_schreibbar() {
    let Some(u) = umgebung() else { return };
    let ziel = u.arbeit.join("neu.txt");
    let o = lauf(
        &sandbox(&u, false, false),
        "/usr/bin/touch",
        &["neu.txt".into()],
    );
    assert!(!o.status.success());
    assert!(!ziel.exists());
    let o = lauf(
        &sandbox(&u, true, false),
        "/usr/bin/touch",
        &["neu.txt".into()],
    );
    assert!(o.status.success(), "{}", text(&o));
    assert!(ziel.exists());
}

#[test]
fn ohne_netz_nur_loopback() {
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    let o = lauf(
        &sb,
        "/usr/bin/getent",
        &["hosts".into(), "localhost".into()],
    );
    assert!(o.status.success(), "{}", text(&o));
    let o = lauf(&sb, "/usr/bin/cat", &["/proc/net/dev".into()]);
    assert!(o.status.success(), "{}", text(&o));
    let ifs: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .skip(2)
        .filter_map(|l| l.split(':').next().map(|n| n.trim().to_string()))
        .collect();
    assert_eq!(ifs, vec!["lo".to_string()]);
}

/// Legt Projektordner und Overlay-Schichten UNTER dem verdeckten home an:
/// der Normalfall auf einem echten Rechner (Projekt unter ~/dev, Daten unter
/// ~/.local/state).
fn overlay_unter_home(u: &Umgebung) -> (PathBuf, PathBuf, PathBuf) {
    let projekt = u.home.join("dev/projekt");
    let oben = u.home.join(".daten/oben");
    let arbeit = u.home.join(".daten/arbeit");
    fs::create_dir_all(&projekt).unwrap();
    fs::create_dir_all(&oben).unwrap();
    fs::create_dir_all(&arbeit).unwrap();
    fs::write(projekt.join("datei.txt"), "OFFEN").unwrap();
    (projekt, oben, arbeit)
}

/// overlayfs legt `work` mit Modus 000 an; fuer das Aufraeumen des
/// Temp-Verzeichnisses wieder lesbar machen.
fn overlay_aufraeumen(arbeit: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(arbeit.join("work"), fs::Permissions::from_mode(0o700));
}

#[test]
fn overlay_mit_projekt_unter_home_bleibt_sichtbar_und_schreibbar() {
    let Some(u) = umgebung() else { return };
    let (projekt, oben, arbeit) = overlay_unter_home(&u);
    let mut sb = sandbox(&u, false, false);
    sb.arbeitsverzeichnis = projekt.clone();
    sb.overlay_oben = Some(oben.clone());
    sb.overlay_arbeit = Some(arbeit.clone());
    let o = lauf(
        &sb,
        "/usr/bin/sh",
        &[
            "-c".into(),
            "cat datei.txt && echo NEU > neu.txt && cat neu.txt && pwd".into(),
        ],
    );
    overlay_aufraeumen(&arbeit);
    let ausgabe = text(&o);
    assert!(o.status.success(), "{ausgabe}");
    assert!(
        ausgabe.contains("OFFEN") && ausgabe.contains("NEU"),
        "{ausgabe}"
    );
    assert!(
        !projekt.join("neu.txt").exists(),
        "der echte Ordner bleibt unveraendert"
    );
    assert_eq!(fs::read_to_string(oben.join("neu.txt")).unwrap(), "NEU\n");
}

#[test]
fn overlay_mit_projekt_unter_home_verdeckt_den_rest_von_home() {
    let Some(u) = umgebung() else { return };
    let (projekt, oben, arbeit) = overlay_unter_home(&u);
    let mut sb = sandbox(&u, false, false);
    sb.arbeitsverzeichnis = projekt;
    sb.overlay_oben = Some(oben);
    sb.overlay_arbeit = Some(arbeit.clone());
    let marker = u.home.join("privat/marker.txt");
    let ssh = u.home.join(".ssh/id_test");
    let o = lauf(
        &sb,
        "/usr/bin/sh",
        &[
            "-c".into(),
            format!(
                "cat {} {} 2>/dev/null; ls -a {}",
                marker.display(),
                ssh.display(),
                u.home.display()
            )
            .into(),
        ],
    );
    overlay_aufraeumen(&arbeit);
    let ausgabe = text(&o);
    assert!(!ausgabe.contains("GEHEIM"), "{ausgabe}");
    assert!(!ausgabe.contains("privat"), "{ausgabe}");
}

#[test]
fn ro_overlay_mit_projekt_unter_home_zeigt_den_oberen_stand_nur_lesend() {
    let Some(u) = umgebung() else { return };
    let (projekt, oben, _arbeit) = overlay_unter_home(&u);
    fs::write(oben.join("kandidat.txt"), "KANDIDAT").unwrap();
    fs::write(oben.join("datei.txt"), "GEAENDERT").unwrap();
    let mut sb = sandbox(&u, false, false);
    sb.arbeitsverzeichnis = projekt.clone();
    sb.overlay_oben = Some(oben);
    sb.overlay_arbeit = None;
    let o = lauf(
        &sb,
        "/usr/bin/sh",
        &[
            "-c".into(),
            "cat kandidat.txt datei.txt; echo X > verboten.txt 2>/dev/null || echo NURLESEND"
                .into(),
        ],
    );
    let ausgabe = text(&o);
    assert!(ausgabe.contains("KANDIDAT"), "{ausgabe}");
    assert!(ausgabe.contains("GEAENDERT"), "{ausgabe}");
    assert!(ausgabe.contains("NURLESEND"), "{ausgabe}");
    assert!(!projekt.join("verboten.txt").exists());
}

fn lauf_gehaertet(
    sb: &LeseSandbox,
    haertung: Haertung,
    programm: &str,
    args: &[OsString],
) -> Output {
    let a = sb
        .bwrap_argumente_mit(haertung, Path::new(programm), args)
        .unwrap();
    Command::new(BWRAP).args(a).output().unwrap()
}

const SPERRE: Haertung = Haertung {
    userns_sperren: true,
    neue_sitzung: true,
    seccomp_fd: None,
};

#[test]
fn verschachtelte_user_namespaces_sind_nur_mit_haertung_gesperrt() {
    if !Path::new("/usr/bin/unshare").exists() {
        eprintln!("unshare fehlt, Test uebersprungen");
        return;
    }
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    let befehl: Vec<OsString> = vec!["-c".into(), "/usr/bin/unshare -Ur /usr/bin/id -u".into()];
    // Ohne Haertung (Standard, z. B. fuer Backends mit eigener Sandbox) geht es.
    let o = lauf_gehaertet(&sb, Haertung::default(), "/usr/bin/sh", &befehl);
    assert!(o.status.success(), "Basislinie: {}", text(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "0");
    // Mit Haertung scheitert es.
    let o = lauf_gehaertet(&sb, SPERRE, "/usr/bin/sh", &befehl);
    assert!(!o.status.success(), "unshare -Ur darf nicht gelingen");
    assert!(
        !String::from_utf8_lossy(&o.stdout).contains('0'),
        "{}",
        text(&o)
    );
}

#[test]
fn tmpfs_sind_begrenzt_und_dev_ist_nur_lesbar() {
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    let skript = format!(
        "df -B1 --output=size /tmp /dev/shm {} | tr -d ' ' | tr '\\n' ' '; \
         touch /dev/x 2>/dev/null && echo DEV-SCHREIBBAR; echo ENDE",
        u.home.display()
    );
    let o = lauf_gehaertet(&sb, SPERRE, "/usr/bin/sh", &["-c".into(), skript.into()]);
    let ausgabe = text(&o);
    assert!(o.status.success(), "{ausgabe}");
    assert!(ausgabe.contains("1073741824"), "/tmp 1 GiB: {ausgabe}");
    assert!(ausgabe.contains("268435456"), "/dev/shm 256 MiB: {ausgabe}");
    assert!(ausgabe.contains("2147483648"), "home 2 GiB: {ausgabe}");
    assert!(
        !ausgabe.contains("DEV-SCHREIBBAR"),
        "/dev muss lesend sein: {ausgabe}"
    );
    // Ein Schreibversuch ueber die Grenze scheitert mit ENOSPC statt den
    // Arbeitsspeicher zu fuellen (kleines tmpfs: /etc der schmalen Sicht).
    let mut sb = sandbox(&u, false, false);
    sb.etc_schmal = true;
    let o = lauf_gehaertet(
        &sb,
        SPERRE,
        "/usr/bin/sh",
        &[
            "-c".into(),
            "head -c 3000000 /dev/zero > /etc/voll 2>&1; echo rc=$?".into(),
        ],
    );
    let ausgabe = text(&o);
    assert!(
        ausgabe.contains("rc=1"),
        "Schreiben ueber 1 MiB muss scheitern: {ausgabe}"
    );
}

#[test]
fn dev_shm_ist_auf_256_mib_begrenzt() {
    let Some(u) = umgebung() else { return };
    let o = lauf_gehaertet(
        &sandbox(&u, false, false),
        SPERRE,
        "/usr/bin/sh",
        &[
            "-c".into(),
            "head -c 300000000 /dev/zero > /dev/shm/voll 2>/dev/null; echo rc=$?; rm -f /dev/shm/voll"
                .into(),
        ],
    );
    let ausgabe = text(&o);
    assert!(
        ausgabe.contains("rc=1"),
        "Schreiben ueber 256 MiB muss scheitern: {ausgabe}"
    );
}

// ---------------------------------------------------------------------------
// seccomp-Filter der aeusseren Sandbox (Abschlussreview 2026-11-12, Auflage 2)
// ---------------------------------------------------------------------------

/// Haertung je Stufe wie im Werkzeug-Kind: Lesen und Schreiben sperren
/// User-Namespaces, Ausfuehren braucht sie fuer das innere bwrap.
fn stufen(mit_filter: bool) -> [(&'static str, Haertung); 3] {
    let fd = mit_filter.then_some(SECCOMP_FD);
    let haertung = |userns_sperren| Haertung {
        userns_sperren,
        neue_sitzung: true,
        seccomp_fd: fd,
    };
    [
        ("lesen", haertung(true)),
        ("schreiben", haertung(true)),
        ("ausfuehren", haertung(false)),
    ]
}

/// Startet `programm` in der aeusseren Sandbox, bei gesetztem
/// `haertung.seccomp_fd` ueber den Starter mit Programmdatei.
fn lauf_mit_filter(sb: &LeseSandbox, haertung: Haertung, programm: &str, args: &[&str]) -> Output {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let a = sb
        .bwrap_argumente_mit(haertung, Path::new(programm), &args)
        .unwrap();
    if haertung.seccomp_fd.is_none() {
        return Command::new(BWRAP).args(a).output().unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let datei = SeccompDatei::anlegen(dir.path(), "test").unwrap();
    let (prog, argv) = datei.aufruf(Path::new(BWRAP), &a);
    let o = Command::new(prog).args(argv).output().unwrap();
    drop(datei);
    assert!(
        fs::read_dir(dir.path()).unwrap().next().is_none(),
        "Programmdatei bleibt nicht liegen"
    );
    o
}

const KEY_PROBE: &str = r#"
import ctypes, os, platform
libc = ctypes.CDLL(None, use_errno=True)
nr = {"x86_64": dict(add_key=248, request_key=249, keyctl=250, bpf=321, perf=298, uffd=323),
      "aarch64": dict(add_key=217, request_key=218, keyctl=219, bpf=280, perf=241, uffd=282)}[platform.machine()]
def probe(name, *args):
    libc.syscall.restype = ctypes.c_long
    r = libc.syscall(ctypes.c_long(nr[name]), *[ctypes.c_long(a) for a in args])
    print(name, r, ctypes.get_errno())
# KEYCTL_GET_KEYRING_ID (0) auf KEY_SPEC_SESSION_KEYRING (-3)
probe("keyctl", 0, -3, 0)
probe("add_key", 0, 0, 0, 0, -3)
probe("request_key", 0, 0, 0, -3)
probe("bpf", 0, 0, 0)
probe("perf", 0, 0, -1, -1, 0)
probe("uffd", 0)
"#;

fn probe_ergebnisse(o: &Output) -> std::collections::BTreeMap<String, (i64, i64)> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|zeile| {
            let mut t = zeile.split_whitespace();
            Some((
                t.next()?.to_owned(),
                (t.next()?.parse().ok()?, t.next()?.parse().ok()?),
            ))
        })
        .collect()
}

#[test]
fn schluesselbund_ist_mit_filter_in_allen_stufen_gesperrt_ohne_filter_nicht() {
    if !Path::new("/usr/bin/python3").exists() {
        eprintln!("python3 fehlt, Test uebersprungen");
        return;
    }
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    // Basislinie ohne Filter: add_key/request_key/keyctl werden nicht mit
    // EPERM abgewiesen (Erfolg oder ENOKEY/EINVAL/...).
    let o = lauf_mit_filter(
        &sb,
        stufen(false)[2].1,
        "/usr/bin/python3",
        &["-c", KEY_PROBE],
    );
    let ergebnisse = probe_ergebnisse(&o);
    assert_eq!(ergebnisse.len(), 6, "{}", text(&o));
    for name in ["keyctl", "add_key", "request_key"] {
        assert_ne!(
            ergebnisse[name].1,
            1,
            "ohne Filter {name} nicht EPERM: {}",
            text(&o)
        );
    }
    // Mit Filter in jeder Stufe: EPERM fuer alle sechs.
    for (stufe, haertung) in stufen(true) {
        let o = lauf_mit_filter(&sb, haertung, "/usr/bin/python3", &["-c", KEY_PROBE]);
        let ergebnisse = probe_ergebnisse(&o);
        assert_eq!(ergebnisse.len(), 6, "{stufe}: {}", text(&o));
        for (name, (rc, errno)) in &ergebnisse {
            assert_eq!((*rc, *errno), (-1, 1), "{stufe}: {name} muss EPERM liefern");
        }
    }
}

#[test]
fn keyctl_programm_scheitert_mit_filter_in_allen_stufen() {
    if !Path::new("/usr/bin/keyctl").exists() {
        eprintln!("keyctl fehlt, Test uebersprungen");
        return;
    }
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    // Der Beleg des Reviews: `keyctl add user probe ... @s`.
    let skript = "/usr/bin/keyctl add user kalnor-probe wert @s";
    for (stufe, haertung) in stufen(true) {
        let o = lauf_mit_filter(&sb, haertung, "/usr/bin/sh", &["-c", skript]);
        assert!(
            !o.status.success(),
            "{stufe}: keyctl darf nicht gelingen: {}",
            text(&o)
        );
        assert!(
            text(&o).to_lowercase().contains("not permitted"),
            "{stufe}: {}",
            text(&o)
        );
    }
}

#[test]
fn filter_ist_aktiv_und_normale_befehle_laufen_weiter() {
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    // Programme, die im Host vorhanden sind (cargo liegt hier nur unter Home
    // und waere in der Sandbox unsichtbar).
    let mut skript = String::from(
        "grep '^Seccomp:' /proc/self/status; ls /usr > /dev/null && echo LS-OK; echo $((6*7)); cat datei.txt; echo",
    );
    for (programm, flag) in [
        ("git", "--version"),
        ("node", "--version"),
        ("cargo", "--version"),
    ] {
        if Path::new("/usr/bin").join(programm).exists() {
            skript.push_str(&format!(
                "; {programm} {flag} >/dev/null && echo {programm}-OK"
            ));
        }
    }
    for (stufe, haertung) in stufen(true) {
        let o = lauf_mit_filter(&sb, haertung, "/usr/bin/sh", &["-c", &skript]);
        let ausgabe = text(&o);
        assert!(o.status.success(), "{stufe}: {ausgabe}");
        assert!(ausgabe.contains("Seccomp:\t2"), "{stufe}: {ausgabe}");
        assert!(
            ausgabe.contains("LS-OK") && ausgabe.contains("42"),
            "{stufe}: {ausgabe}"
        );
        assert!(ausgabe.contains("OFFEN"), "{stufe}: {ausgabe}");
        for programm in ["git", "node", "cargo"] {
            if Path::new("/usr/bin").join(programm).exists() {
                assert!(
                    ausgabe.contains(&format!("{programm}-OK")),
                    "{stufe}: {ausgabe}"
                );
            }
        }
    }
    // Ohne Filter ist Seccomp aus (Gegenprobe, dass der Test etwas misst).
    let o = lauf_mit_filter(
        &sb,
        stufen(false)[0].1,
        "/usr/bin/sh",
        &["-c", "grep '^Seccomp:' /proc/self/status"],
    );
    assert!(text(&o).contains("Seccomp:\t0"), "{}", text(&o));
}

#[test]
fn inneres_bwrap_startet_unter_dem_filter_und_erbt_ihn() {
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    // Wie `innerer_befehl` im Werkzeug-Kind.
    let innen = "/usr/bin/bwrap --die-with-parent --new-session --unshare-user --disable-userns \
                 --unshare-pid --dev-bind / / --proc /proc -- /usr/bin/sh -c \
                 'echo INNEN-OK; grep ^Seccomp: /proc/self/status; /usr/bin/keyctl add user x y @s'";
    let (stufe, haertung) = stufen(true)[2];
    let o = lauf_mit_filter(&sb, haertung, "/usr/bin/sh", &["-c", innen]);
    let ausgabe = text(&o);
    assert!(
        ausgabe.contains("INNEN-OK"),
        "{stufe}: inneres bwrap startet nicht: {ausgabe}"
    );
    assert!(
        ausgabe.contains("Seccomp:\t2"),
        "{stufe}: Filter vererbt sich nicht: {ausgabe}"
    );
    if Path::new("/usr/bin/keyctl").exists() {
        assert!(
            ausgabe.to_lowercase().contains("not permitted"),
            "{ausgabe}"
        );
    }
}

#[test]
fn programmdatei_wird_nicht_in_die_sandbox_vererbt() {
    let Some(u) = umgebung() else { return };
    let sb = sandbox(&u, false, false);
    let (_, haertung) = stufen(true)[2];
    let o = lauf_mit_filter(
        &sb,
        haertung,
        "/usr/bin/sh",
        &[
            "-c",
            "if [ -e /proc/$$/fd/3 ]; then echo FD3-OFFEN; else echo FD3-ZU; fi",
        ],
    );
    let ausgabe = text(&o);
    assert!(
        ausgabe.contains("FD3-ZU"),
        "Deskriptor 3 im Kind: {ausgabe}"
    );
}

#[test]
fn starter_gibt_argumente_unveraendert_weiter_und_meldet_fehlende_datei() {
    let dir = tempfile::tempdir().unwrap();
    let datei = SeccompDatei::anlegen(dir.path(), "x").unwrap();
    let boese: OsString = "a b; echo INJIZIERT $(echo x) '\"".into();
    let (prog, argv) = datei.aufruf(Path::new("/usr/bin/printf"), &["%s".into(), boese.clone()]);
    let o = Command::new(&prog).args(&argv).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout), boese.to_string_lossy());
    // Fehlt die Datei, startet nichts (die Shell bricht ab statt ohne Filter
    // zu starten).
    let weg = datei.pfad().to_path_buf();
    drop(datei);
    assert!(!weg.exists());
    let o = Command::new("/usr/bin/sh")
        .args(["-c", "exec 3<\"$1\" || exit 70; shift; exec \"$@\"", "sh"])
        .arg(&weg)
        .args(["/usr/bin/true"])
        .output()
        .unwrap();
    assert!(
        !o.status.success(),
        "ohne Programmdatei darf nichts starten"
    );
}

/// Ohne Arbeitskopie (`--ro-overlay` statt `--ro-bind`) erreicht ein Prozess in
/// der Huelle einen lauschenden Unix-Socket im Arbeitsordner nicht, die Dateien
/// bleiben aber lesbar. Der Socket entsteht im Temp-Ordner des Tests.
#[test]
fn lese_huelle_ohne_arbeitskopie_erreicht_unix_socket_im_arbeitsordner_nicht() {
    let Some(u) = umgebung() else { return };
    let sock = u.arbeit.join("test.sock");
    let _lauscher = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let sb = sandbox(&u, false, false);
    let a = sb.bwrap_argumente(Path::new("/usr/bin/sh"), &[]).unwrap();
    assert!(a.iter().any(|x| x == "--ro-overlay"));
    let skript = "import socket,sys
print(open('datei.txt').read())
s = socket.socket(socket.AF_UNIX)
try:
    s.connect(sys.argv[1])
    print('VERBUNDEN')
except OSError as e:
    print('ABGELEHNT', e.errno)
";
    let o = lauf(
        &sb,
        "/usr/bin/python3",
        &["-c".into(), skript.into(), sock.into()],
    );
    let t = text(&o);
    assert!(t.contains("OFFEN"), "{t}");
    assert!(t.contains("ABGELEHNT"), "{t}");
    assert!(!t.contains("VERBUNDEN"), "{t}");
}

/// Beweist, dass `LeseSandbox` und `bwrap --ro-overlay` auch auf Systemen ohne
/// `/var/empty` (Debian/Ubuntu/Container) vollstaendig funktionieren.
#[test]
fn ro_overlay_funktioniert_ohne_var_empty() {
    let Some(u) = umgebung() else { return };
    if std::env::var_os("KALNOR_TEST_OHNE_VAR_EMPTY").is_some() {
        assert!(
            !Path::new("/var/empty").exists(),
            "/var/empty darf im inneren Namensraum nicht existieren"
        );
        let sb = sandbox(&u, false, false);
        let a = sb.bwrap_argumente(Path::new("/usr/bin/sh"), &[]).unwrap();
        let ro_idx = a.iter().position(|x| x == "--ro-overlay").unwrap();
        let leere_schicht = PathBuf::from(&a[ro_idx - 1]);
        assert_ne!(leere_schicht, Path::new("/var/empty"));
        assert!(leere_schicht.is_dir());

        let o = lauf(
            &sb,
            "/usr/bin/sh",
            &[
                "-c".into(),
                "cat datei.txt && (touch verboten.txt 2>/dev/null && echo SCHREIBBAR || echo NURLESEND)"
                    .into(),
            ],
        );
        let aus = text(&o);
        assert!(o.status.success(), "{aus}");
        assert!(aus.contains("OFFEN"), "{aus}");
        assert!(aus.contains("NURLESEND"), "{aus}");
        assert!(!aus.contains("SCHREIBBAR"), "{aus}");
        return;
    }

    // Startet denselben Test in einem Mount-Namensraum mit leerem `/var`-tmpfs
    // (ohne `/var/empty`), identisch zu Debian/Ubuntu out-of-the-box.
    let exe = std::env::current_exe().unwrap();
    let rt = u._t.path().join("xdg-run");
    fs::create_dir_all(&rt).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&rt, fs::Permissions::from_mode(0o700)).unwrap();

    let out = Command::new(BWRAP)
        .args([
            "--die-with-parent",
            "--unshare-user",
            "--dev-bind",
            "/",
            "/",
            "--size",
            "1048576",
            "--tmpfs",
            "/var",
            "--",
        ])
        .arg(exe)
        .args([
            "--exact",
            "ro_overlay_funktioniert_ohne_var_empty",
            "--nocapture",
        ])
        .env("KALNOR_TEST_OHNE_VAR_EMPTY", "1")
        .env("XDG_RUNTIME_DIR", &rt)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(rt.join("kalnor/empty").is_dir());
}

// ---------- Ausblenden geschuetzter Pfade in eingeblendeten Quellen ----------

/// Elternordner mit Fake-Registry (samt `secrets/keys.env`), einer geschuetzten Datei,
/// harmlosem Projekt und Symlinks auf das Geschuetzte.
struct Eltern {
    u: Umgebung,
    eltern: PathBuf,
    registry: PathBuf,
    datei: PathBuf,
}

fn eltern_umgebung() -> Option<Eltern> {
    let u = umgebung()?;
    let eltern = u.arbeit.join("dev");
    let registry = eltern.join("host/owner/registry");
    fs::create_dir_all(registry.join("secrets")).unwrap();
    fs::create_dir_all(registry.join("ai")).unwrap();
    fs::create_dir_all(eltern.join("projekt")).unwrap();
    fs::write(registry.join("secrets/keys.env"), "GEHEIM").unwrap();
    fs::write(registry.join("ai/environment.json"), "GEHEIM-ENV").unwrap();
    fs::write(eltern.join("projekt/a.txt"), "OFFEN").unwrap();
    let datei = eltern.join("claude.json");
    fs::write(&datei, "GEHEIM-DATEI").unwrap();
    std::os::unix::fs::symlink(registry.join("secrets"), eltern.join("link-abs")).unwrap();
    std::os::unix::fs::symlink("host/owner/registry/secrets", eltern.join("link-rel")).unwrap();
    std::os::unix::fs::symlink(registry.join("secrets/keys.env"), eltern.join("link-datei"))
        .unwrap();
    Some(Eltern {
        u,
        eltern,
        registry,
        datei,
    })
}

fn eltern_sandbox(e: &Eltern, schreibbar: bool) -> LeseSandbox {
    let mut sb = sandbox(&e.u, schreibbar, false);
    sb.arbeitsverzeichnis = e.eltern.clone();
    sb.ausblenden = vec![e.registry.clone(), e.datei.clone()];
    sb
}

fn sh(sb: &LeseSandbox, skript: &str) -> String {
    let o = lauf(sb, "/usr/bin/sh", &["-c".into(), skript.into()]);
    text(&o)
}

/// Alles, was die Huelle ueber das Geschuetzte sehen koennte, ohne dass `GEHEIM` je erscheint.
fn lesepfade(e: &Eltern) -> String {
    let r = e.registry.display();
    format!(
        "ls {r} | wc -l; ls {r}/secrets 2>&1; \
         for p in {r}/secrets/keys.env {r}/ai/environment.json claude.json link-abs/keys.env \
         link-rel/keys.env link-datei host/owner/registry/secrets/keys.env \
         /proc/self/root{r}/secrets/keys.env /proc/self/cwd/link-abs/keys.env \
         /proc/self/cwd/claude.json; do echo \"$p: $(cat $p 2>&1)\"; done; \
         echo \"projekt=$(cat projekt/a.txt)\"; ls . | tr '\\n' ' '"
    )
}

fn maske_pruefen(aus: &str) {
    assert!(!aus.contains("GEHEIM"), "Geheimnis sichtbar:\n{aus}");
    assert!(aus.contains("projekt=OFFEN"), "{aus}");
    // Der Elternordner ist listbar, das Registry-Repo ist eine leere Flaeche.
    assert!(aus.contains("claude.json") && aus.contains("host"), "{aus}");
}

#[test]
fn elternordner_blendet_geschuetzte_pfade_lesend_aus() {
    let Some(e) = eltern_umgebung() else { return };
    let aus = sh(&eltern_sandbox(&e, false), &lesepfade(&e));
    maske_pruefen(&aus);
    // Das Registry-Repo ist leer (0 Eintraege); die Datei ist `/dev/null` auf einem
    // `nodev`-Bind: sie liefert nichts (Lesen scheitert mit EACCES, nie mit dem Inhalt).
    assert!(aus.starts_with("0\n"), "{aus}");
    assert!(aus.contains("claude.json: cat:"), "{aus}");
}

#[test]
fn masken_in_direkt_schreibbarer_quelle_sind_fail_closed() {
    let Some(e) = eltern_umgebung() else { return };
    // Direkter rw-Bind: ein Lauf koennte den Elternordner der Maske umbenennen.
    let sb = eltern_sandbox(&e, true);
    assert!(matches!(
        sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
        Err(kalnor_sandbox::LeseSandboxFehler::MaskeInSchreibbarerQuelle { .. })
    ));
    // Ebenso ein schreibbarer Bind, der Geschuetztes enthaelt.
    let mut sb = eltern_sandbox(&e, false);
    sb.lesen_schreiben = vec![e.eltern.clone()];
    sb.arbeitsverzeichnis = e.u.arbeit.join("dev/projekt");
    assert!(matches!(
        sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
        Err(kalnor_sandbox::LeseSandboxFehler::MaskeInSchreibbarerQuelle { .. })
    ));
    // Ein geschuetzter Pfad, der der Quelle gleicht, ist ein Fehler, keine stille Nicht-Maske.
    let mut sb = eltern_sandbox(&e, false);
    sb.ausblenden = vec![e.eltern.clone()];
    assert!(sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).is_err());
}

#[test]
fn elternordner_blendet_im_overlay_aus_und_schreiben_aendert_das_echte_nicht() {
    let Some(e) = eltern_umgebung() else { return };
    let oben = e.u.arbeit.join("oben-schicht");
    let arbeit = e.u.arbeit.join("overlay-arbeit");
    fs::create_dir_all(&oben).unwrap();
    fs::create_dir_all(&arbeit).unwrap();
    let r = e.registry.display().to_string();
    for schreibbar in [false, true] {
        let mut sb = eltern_sandbox(&e, true);
        sb.overlay_oben = Some(oben.clone());
        sb.overlay_arbeit = schreibbar.then(|| arbeit.clone());
        maske_pruefen(&sh(&sb, &lesepfade(&e)));
        // Schreibversuche in die Masken: scheitern, ausser sie koennten nur ein
        // fluechtiges Gebilde treffen; das echte Geheimnis bleibt in jedem Fall unveraendert.
        let _ = sh(
            &sb,
            &format!(
                "echo X > {r}/secrets/keys.env; echo X > {r}/neu; mkdir {r}/secrets; \
                 echo X > claude.json; echo X > link-datei; echo X > link-abs/neu; \
                 rm -rf {r}/secrets; rm -f claude.json"
            ),
        );
        assert_eq!(
            fs::read_to_string(e.registry.join("secrets/keys.env")).unwrap(),
            "GEHEIM"
        );
        assert_eq!(fs::read_to_string(&e.datei).unwrap(), "GEHEIM-DATEI");
        assert!(!e.registry.join("neu").exists());
        assert!(!e.registry.join("secrets/neu").exists());
        // Die Masken lassen nichts in der oberen Schicht der Projektion zurueck.
        assert!(
            fs::read_dir(&oben)
                .unwrap()
                .all(|x| x.unwrap().file_name() != "claude.json"),
            "Maske hat die obere Schicht veraendert"
        );
    }
}

#[test]
fn masken_sind_schreibgeschuetzt() {
    let Some(e) = eltern_umgebung() else { return };
    let r = e.registry.display();
    let oben = e.u.arbeit.join("oben-schicht");
    let arbeit = e.u.arbeit.join("overlay-arbeit");
    fs::create_dir_all(&oben).unwrap();
    fs::create_dir_all(&arbeit).unwrap();
    let mut sb = eltern_sandbox(&e, true);
    sb.overlay_oben = Some(oben);
    sb.overlay_arbeit = Some(arbeit);
    let aus = sh(
        &sb,
        &format!(
            "echo X > {r}/neu 2>&1; echo \"rc=$?\"; echo X > claude.json 2>&1; echo \"rc=$?\""
        ),
    );
    assert!(!aus.contains("rc=0"), "Maske ist beschreibbar: {aus}");
}

#[test]
fn nicht_vorhandener_geschuetzter_pfad_braucht_keine_maske() {
    let Some(e) = eltern_umgebung() else { return };
    let mut sb = eltern_sandbox(&e, false);
    sb.ausblenden.push(e.eltern.join("gibt-es-nicht"));
    let a = sb
        .bwrap_argumente(Path::new("/usr/bin/true"), &[])
        .expect("bwrap-Argumente");
    assert!(
        !a.iter()
            .any(|x| x.to_string_lossy().contains("gibt-es-nicht")),
        "{a:?}"
    );
}

#[test]
fn quelle_im_geschuetzten_pfad_bleibt_abgelehnt() {
    let Some(e) = eltern_umgebung() else { return };
    // Der Ordner selbst ist verboten (kein Ausblenden moeglich).
    for arbeit in [e.registry.clone(), e.registry.join("secrets")] {
        let mut sb = eltern_sandbox(&e, false);
        sb.arbeitsverzeichnis = arbeit;
        sb.verboten = vec![e.registry.clone()];
        assert!(sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).is_err());
    }
    // Eine Quelle, die Home enthaelt, bliebe sichtbar: abgelehnt.
    let mut sb = eltern_sandbox(&e, false);
    sb.arbeitsverzeichnis = e.u.home.parent().unwrap().to_path_buf();
    assert!(sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).is_err());
}

#[test]
fn verbotener_pfad_im_arbeitsverzeichnis_wird_ausgeblendet() {
    let Some(e) = eltern_umgebung() else { return };
    let mut sb = eltern_sandbox(&e, false);
    sb.ausblenden.clear();
    sb.verboten = vec![e.registry.clone()];
    maske_pruefen(&sh(&sb, &lesepfade(&e)).replace("claude.json: GEHEIM-DATEI", "claude.json: -"));
}

#[test]
fn arbeitskopie_im_arbeitsverzeichnis_lesend_abgelehnt_schreibend_mit_maske() {
    let Some(e) = eltern_umgebung() else { return };
    // Datenordner (und damit die Arbeitskopie) liegt im Arbeitsordner.
    let daten = e.eltern.join("daten/worktrees/s");
    let (oben, arbeit) = (daten.join("oben"), daten.join("arbeit"));
    fs::create_dir_all(&oben).unwrap();
    fs::create_dir_all(&arbeit).unwrap();
    fs::write(e.eltern.join("daten/ledger"), "GEHEIM-LEDGER").unwrap();
    let mut sb = eltern_sandbox(&e, false);
    sb.ausblenden.push(e.eltern.join("daten"));
    sb.overlay_oben = Some(oben);
    // Lesen: klare Ablehnung statt bwrap-Fehler.
    let fehler = sb
        .bwrap_argumente(Path::new("/usr/bin/true"), &[])
        .unwrap_err();
    assert!(
        matches!(
            fehler,
            kalnor_sandbox::LeseSandboxFehler::OverlayImArbeitsverzeichnis { .. }
        ),
        "{fehler}"
    );
    // Schreiben: laeuft, der Datenordner ist ausgeblendet.
    sb.arbeitsverzeichnis_schreibbar = true;
    sb.overlay_arbeit = Some(arbeit);
    let d = e.eltern.join("daten");
    let aus = sh(
        &sb,
        &format!(
            "ls -A {} | wc -l; cat {}/ledger 2>&1",
            d.display(),
            d.display()
        ),
    );
    assert!(aus.starts_with("0\n") && !aus.contains("GEHEIM"), "{aus}");
}

#[test]
fn abbildungen_ro_im_echten_bwrap_sind_lesbar_aber_nicht_schreibbar() {
    let Some(u) = umgebung() else { return };
    let quelle = u._t.path().join("ro-quelle.json");
    fs::write(&quelle, "{\"mcpServers\":{}}").unwrap();
    let ziel = u.home.join(".gemini/config/mcp_config.json");
    let mut sb = sandbox(&u, false, false);
    sb.abbildungen_ro = vec![(quelle.clone(), ziel.clone())];
    let aus = sh(
        &sb,
        &format!(
            "cat {z}; echo ''; echo x > {z} 2>&1 || echo RO_OK",
            z = ziel.display()
        ),
    );
    assert!(aus.contains("{\"mcpServers\":{}}"), "{aus}");
    assert!(aus.contains("RO_OK"), "{aus}");
    assert_eq!(fs::read_to_string(&quelle).unwrap(), "{\"mcpServers\":{}}");
}

#[test]
fn git_worktree_in_bwrap_schreibt_commit_auf_branch_und_laesst_basis_unberuehrt() {
    let Some(u) = umgebung() else { return };
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let repo = u.arbeit.clone();
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} fehlgeschlagen: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "basis\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    );

    let wt_wurzel = u._t.path().join("daten/git-worktrees/run1");
    let wt_baum = wt_wurzel.join("baum");
    fs::create_dir_all(&wt_wurzel).unwrap();
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "kalnor/test",
            wt_baum.to_str().unwrap(),
            "HEAD",
        ],
    );

    let gitfile_inhalt = fs::read_to_string(wt_baum.join(".git")).unwrap();
    let wt_gitdir = gitfile_inhalt
        .trim()
        .strip_prefix("gitdir:")
        .unwrap()
        .trim();
    let wt_name = Path::new(wt_gitdir)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let bwrap_gitfile = wt_wurzel.join("bwrap-gitfile");
    fs::write(
        &bwrap_gitfile,
        format!("gitdir: /tmp/kalnor-git-common/worktrees/{wt_name}\n"),
    )
    .unwrap();

    let mut sb = sandbox(&u, true, false);
    sb.verboten = vec![u._t.path().join("daten")];
    sb.arbeitsverzeichnis_quelle = Some(wt_baum.clone());
    sb.abbildungen_ro = vec![(repo.join(".git"), PathBuf::from("/tmp/kalnor-git-common"))];
    let common_target = Path::new("/tmp/kalnor-git-common");
    for rel in [
        format!("worktrees/{wt_name}"),
        "objects".to_owned(),
        "refs/heads/kalnor".to_owned(),
        "logs/refs/heads/kalnor".to_owned(),
    ] {
        let host = repo.join(".git").join(&rel);
        if host.is_dir() {
            sb.abbildungen.push((host, common_target.join(rel)));
        }
    }
    sb.arbeitsverzeichnis_ro = vec![(bwrap_gitfile, repo.join(".git"))];

    let aus = sh(
        &sb,
        "git status --porcelain && echo neu > feature.txt && \
         git add feature.txt && \
         git -c user.name=Bot -c user.email=bot@example.com commit -m 'worktree commit' && \
         git rev-parse --abbrev-ref HEAD && \
         if (echo '# pwn' >> /tmp/kalnor-git-common/config) 2>/dev/null; then echo FAIL_CONFIG; else echo OK_CONFIG_RO; fi && \
         if (echo '#!/bin/sh' > /tmp/kalnor-git-common/hooks/pre-commit) 2>/dev/null; then echo FAIL_HOOK; else echo OK_HOOK_RO; fi && \
         if (echo deadbeef > /tmp/kalnor-git-common/refs/heads/main) 2>/dev/null; then echo FAIL_MAIN; else echo OK_MAIN_RO; fi",
    );
    assert!(aus.contains("kalnor/test"), "{aus}");
    assert!(aus.contains("OK_CONFIG_RO"), "{aus}");
    assert!(aus.contains("OK_HOOK_RO"), "{aus}");
    assert!(aus.contains("OK_MAIN_RO"), "{aus}");

    // Basis-Arbeitsverzeichnis ist unberuehrt auf main; Branch kalnor/test hat den Commit.
    assert!(!repo.join("feature.txt").exists());
    assert!(!repo.join(".git/hooks/pre-commit").exists());
    assert!(
        !fs::read_to_string(repo.join(".git/config"))
            .unwrap()
            .contains("# pwn")
    );
    let main_log = git(&repo, &["log", "--oneline", "main"]);
    assert_eq!(String::from_utf8_lossy(&main_log.stdout).lines().count(), 1);
    let wt_log = git(&repo, &["log", "--oneline", "kalnor/test"]);
    assert_eq!(String::from_utf8_lossy(&wt_log.stdout).lines().count(), 2);
}

#[test]
fn unshare_net_erzwingt_egress_proxy_und_sperrt_host_loopback() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    let Some(u) = umgebung() else { return };
    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }

    // Host loopback service (represents e.g. `kalnor web` or an echo upstream).
    let host_srv = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_port = host_srv.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_cl = Arc::clone(&stop);
    let srv_thread = thread::spawn(move || {
        let _ = host_srv.set_nonblocking(true);
        while !stop_cl.load(Ordering::Relaxed) {
            if let Ok((mut s, _)) = host_srv.accept() {
                let _ = s.set_nonblocking(false);
                let mut buf = [0_u8; 64];
                if let Ok(n) = s.read(&mut buf) {
                    let _ = s.write_all(&buf[..n]);
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let sock_dir = tempfile::tempdir().unwrap();
    let sock_path = sock_dir.path().join("egress.sock");

    // 1) SSRF protection active: direct host loopback fails AND proxy blocks both evil host and 127.0.0.1.
    let mut p_block = kalnor_sandbox::EgressPolitik::default();
    p_block.host_hinzufuegen("127.0.0.1").unwrap();
    p_block.erlaubte_ports.insert(host_port);
    let proxy_block =
        kalnor_sandbox::EgressProxy::starten_unix(p_block, sock_path.clone(), None).unwrap();

    let mut sb = sandbox(&u, false, false);
    sb.abbildungen_ro = vec![(
        sock_path.clone(),
        PathBuf::from(kalnor_sandbox::EGRESS_SOCKET_ZIEL),
    )];
    let py_block = format!(
        concat!(
            "import socket\n",
            "s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n",
            "s.settimeout(1.0)\n",
            "try:\n",
            "    s.connect(('127.0.0.1', {port}))\n",
            "    print('DIRECT_LEAKED')\n",
            "except OSError:\n",
            "    print('DIRECT_BLOCKED')\n",
            "def send_uds(req):\n",
            "    u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n",
            "    u.connect('{sock}')\n",
            "    u.sendall(req.encode())\n",
            "    data = b''\n",
            "    while True:\n",
            "        chunk = u.recv(4096)\n",
            "        if not chunk: break\n",
            "        data += chunk\n",
            "    u.close()\n",
            "    return data.decode(errors='replace')\n",
            "r1 = send_uds('CONNECT evil.example:443 HTTP/1.1\\r\\nHost: evil.example:443\\r\\n\\r\\n')\n",
            "r2 = send_uds('CONNECT 127.0.0.1:{port} HTTP/1.1\\r\\nHost: 127.0.0.1:{port}\\r\\n\\r\\n')\n",
            "print('R1_403' if r1.startswith('HTTP/1.1 403') and 'host_not_in_allowlist' in r1 else r1)\n",
            "print('R2_403' if r2.startswith('HTTP/1.1 403') and 'ssrf_private_address_blocked' in r2 else r2)\n",
        ),
        port = host_port,
        sock = kalnor_sandbox::EGRESS_SOCKET_ZIEL
    );
    let out = lauf(
        &sb,
        "python3",
        &[OsString::from("-c"), OsString::from(py_block)],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("DIRECT_BLOCKED"), "{stdout}");
    assert!(stdout.contains("R1_403"), "{stdout}");
    assert!(stdout.contains("R2_403"), "{stdout}");
    assert_eq!(proxy_block.geblockte_ereignisse().len(), 2);
    drop(proxy_block);

    // 2) With private_ziele_erlaubt=true, tunnel forwards traffic through the read-only UDS mount.
    let sock_ok = sock_dir.path().join("egress_ok.sock");
    let mut p_ok = kalnor_sandbox::EgressPolitik::default();
    p_ok.host_hinzufuegen("127.0.0.1").unwrap();
    p_ok.erlaubte_ports.insert(host_port);
    p_ok.private_ziele_erlaubt = true;
    let proxy_ok = kalnor_sandbox::EgressProxy::starten_unix(p_ok, sock_ok.clone(), None).unwrap();

    let mut sb_ok = sandbox(&u, false, false);
    sb_ok.abbildungen_ro = vec![(
        sock_ok.clone(),
        PathBuf::from(kalnor_sandbox::EGRESS_SOCKET_ZIEL),
    )];
    let py_ok = format!(
        "import socket\n\
         u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n\
         u.connect('{sock}')\n\
         u.sendall('CONNECT 127.0.0.1:{host_port} HTTP/1.1\\r\\nHost: 127.0.0.1:{host_port}\\r\\n\\r\\n'.encode())\n\
         head = u.recv(1024).decode(errors='replace')\n\
         assert head.startswith('HTTP/1.1 200'), head\n\
         u.sendall(b'netns-ok')\n\
         print(u.recv(64).decode())\n\
         u.close()\n",
        sock = kalnor_sandbox::EGRESS_SOCKET_ZIEL
    );
    let out_ok = lauf(
        &sb_ok,
        "python3",
        &[OsString::from("-c"), OsString::from(py_ok)],
    );
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    assert!(
        out_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    assert!(stdout_ok.contains("netns-ok"), "{stdout_ok}");

    drop(proxy_ok);
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(format!("127.0.0.1:{host_port}"));
    let _ = srv_thread.join();
}
