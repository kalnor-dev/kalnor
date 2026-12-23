//! Kindprozesse fuer vertrauenswuerdige installierte Clients. Der Job
//! ueberwacht die Prozesslebensdauer und vererbt nur die angegebenen Pipes.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use win_custody::{Job, JobLimits, Launch, WaitOutcome};

use crate::wissen::windows::Wurzel;

const MAX_AUSGABE: u64 = 1024 * 1024;

pub(crate) fn run_mit_timeout(
    programm: &Path,
    args: &[&str],
    frist: Duration,
    extra_env: &[(&str, &str)],
) -> Result<(i32, String, String), String> {
    let (code, out, err) =
        ausfuehren(programm, args, frist, extra_env, false, None).map_err(|e| e.to_string())?;
    Ok((
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    ))
}

pub(crate) fn codex_konto(programm: &Path) -> io::Result<Vec<u8>> {
    const EINGABE: &str = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"kalnor-inventory","version":"0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"account/read","params":{}}"#,
        "\n"
    );
    let (code, out, _) = ausfuehren(
        programm,
        &["app-server"],
        Duration::from_secs(10),
        &[],
        false,
        Some(EINGABE.as_bytes()),
    )?;
    if code != 0 {
        return Err(io::Error::other(
            "Codex-Kontostatus konnte nicht ermittelt werden",
        ));
    }
    Ok(out)
}

pub(crate) fn wsl_distributionen() -> io::Result<String> {
    let system =
        winsafe::GetSystemDirectory().map_err(|e| io::Error::from_raw_os_error(e.raw() as i32))?;
    let programm = Path::new(&system).join("wsl.exe");
    let (code, out, _) = ausfuehren(
        &programm,
        &["--list", "--quiet"],
        Duration::from_secs(10),
        &[],
        true,
        None,
    )?;
    if code != 0 {
        return Err(io::Error::other(
            "Windows konnte die WSL-Distributionen nicht auflisten",
        ));
    }
    wsl_text(&out)
}

fn wsl_text(bytes: &[u8]) -> io::Result<String> {
    let utf16 = bytes
        .strip_prefix(&[0xff, 0xfe])
        .or_else(|| bytes.contains(&0).then_some(bytes));
    if let Some(bytes) = utf16 {
        if !bytes.len().is_multiple_of(2) {
            return Err(io::Error::other("Unvollstaendige Windows-Ausgabe"));
        }
        let text: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| u16::from_le_bytes(b))
            .collect();
        return String::from_utf16(&text).map_err(io::Error::other);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8(bytes.to_vec()).map_err(io::Error::other)
}

fn ausfuehren(
    programm: &Path,
    args: &[&str],
    frist: Duration,
    extra_env: &[(&str, &str)],
    systemdatei: bool,
    eingabe: Option<&[u8]>,
) -> io::Result<(i32, Vec<u8>, Vec<u8>)> {
    if !programm.is_absolute()
        || !programm
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::other(
            "Nur absolute Pfade auf Windows-Executables sind erlaubt",
        ));
    }
    let eltern = programm
        .parent()
        .ok_or_else(|| io::Error::other("Executable ohne Ordner"))?;
    let dateiname = programm
        .file_name()
        .ok_or_else(|| io::Error::other("Executable ohne Namen"))?;
    let basis = Wurzel::oeffnen(eltern)?;
    let _exe = if systemdatei {
        // Systemprogramme koennen einen zweiten WinSxS-Hardlink haben.
        basis.oeffne_systemdatei(Path::new(dateiname))?
    } else {
        basis.oeffne_datei(Path::new(dateiname))?
    };
    let home = super::home_dir().map_err(io::Error::other)?;
    let home = Wurzel::schreibend_oeffnen(&home)?;
    let job = Job::create(
        &JobLimits::new()
            .kill_on_close(true)
            .die_on_unhandled_exception(true),
    )?;
    // Die einzige Eingabe stammt aus codex_konto und passt vollstaendig in
    // die Wartepuffer der Pipe, auch falls der Kindprozess nicht liest.
    let (stdin, sende_stdin) = if eingabe.is_some() {
        let (lesen, schreiben) = win_custody::anonymous_pipe()?;
        (lesen, Some(schreiben))
    } else {
        (win_custody::null_device()?, None)
    };
    let (ausgabe, kind_stdout) = win_custody::anonymous_pipe()?;
    let (fehler, kind_stderr) = win_custody::anonymous_pipe()?;
    let deadline = Instant::now() + frist;
    let mut launch = Launch::new(programm);
    launch
        .args(args)
        .env_clear()
        .env("HOME", home.pfad())
        .current_dir(home.pfad())
        .stdin(&stdin)
        .stdout(&kind_stdout)
        .stderr(&kind_stderr)
        .create_no_window(true);
    for name in [
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PATH",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "TEMP",
        "TMP",
        "CODEX_HOME",
    ] {
        if let Some(wert) = std::env::var_os(name) {
            launch.env(name, wert);
        }
    }
    for (name, wert) in extra_env {
        launch.env(name, wert);
    }
    let prozess = launch.spawn_in_job(&job)?;
    drop(launch);
    drop(stdin);
    drop(kind_stdout);
    drop(kind_stderr);
    let stdout = lese_pipe(File::from(ausgabe));
    let stderr = lese_pipe(File::from(fehler));
    if let (Some(daten), Some(senden)) = (eingabe, sende_stdin) {
        File::from(senden).write_all(daten)?;
    }
    let termin = prozess.wait(Some(deadline.saturating_duration_since(Instant::now())))?;
    if termin != WaitOutcome::Signaled {
        job.terminate(1)?;
        let _ = prozess.wait(Some(Duration::from_secs(5)))?;
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Zeitlimit der Agenten-CLI ueberschritten",
        ));
    }
    let code = prozess
        .exit_code()?
        .ok_or_else(|| io::Error::other("Exitcode fehlt"))?;
    job.terminate(1)?;
    let stdout = stdout
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| io::Error::other("stdout konnte nicht vollstaendig gelesen werden"))??;
    let stderr = stderr
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| io::Error::other("stderr konnte nicht vollstaendig gelesen werden"))??;
    let code = i32::try_from(code).unwrap_or(1);
    Ok((code, stdout, stderr))
}

fn lese_pipe(datei: File) -> std::sync::mpsc::Receiver<io::Result<Vec<u8>>> {
    let (sende, empfange) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let ergebnis = datei
            .take(MAX_AUSGABE + 1)
            .read_to_end(&mut bytes)
            .and_then(|anzahl| {
                if anzahl as u64 > MAX_AUSGABE {
                    return Err(io::Error::other("Ausgabegrenze ueberschritten"));
                }
                Ok(bytes)
            });
        let _ = sende.send(ergebnis);
    });
    empfange
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const MODUS: &str = "KALNOR_TEST_KIND";
    const MARKE: &str = "KALNOR_TEST_MARKE";
    const KIND: &str = "env_sync::prozess::tests::kind_fixture";

    #[test]
    fn wsl_liste_verarbeitet_utf16_und_weist_unvollstaendige_einheiten_ab() {
        let bytes: Vec<_> = "\u{00c4}rch\r\nUbuntu\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(wsl_text(&bytes).unwrap(), "\u{00c4}rch\r\nUbuntu\r\n");
        assert!(wsl_text(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(wsl_text(b"\xef\xbb\xbfUbuntu\r\n").unwrap(), "Ubuntu\r\n");
    }

    #[test]
    fn kind_fixture() {
        match std::env::var(MODUS).as_deref() {
            Ok("argumente") => println!("literal & | < > %PATH%"),
            Ok("ausgabe") => println!("{}", "x".repeat(MAX_AUSGABE as usize + 1)),
            Ok("eltern") => {
                let mut kind = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", KIND, "--nocapture"])
                    .env(MODUS, "enkeln")
                    .spawn()
                    .unwrap();
                let _ = kind.wait();
            }
            Ok("enkeln") => {
                let start = std::env::var_os(MARKE).unwrap();
                let start = Path::new(&start);
                std::fs::write(start, b"").unwrap();
                std::thread::sleep(Duration::from_secs(2));
                std::fs::write(start.with_extension("fertig"), b"").unwrap();
            }
            _ => {}
        }
    }

    #[test]
    fn job_beendet_teile_des_prozessbaums_und_begrenzt_ausgabe() {
        let exe = std::env::current_exe().unwrap();
        let args = ["--exact", KIND, "--nocapture"];
        let (code, stdout, _) =
            run_mit_timeout(&exe, &args, Duration::from_secs(5), &[(MODUS, "argumente")]).unwrap();
        assert_eq!(code, 0);
        assert!(stdout.contains("literal & | < > %PATH%"));
        assert!(
            run_mit_timeout(
                &exe.with_extension("cmd"),
                &args,
                Duration::from_secs(5),
                &[]
            )
            .is_err()
        );

        let grenze = run_mit_timeout(&exe, &args, Duration::from_secs(5), &[(MODUS, "ausgabe")])
            .unwrap_err();
        assert!(grenze.contains("Ausgabegrenze"), "{grenze}");

        let t = tempfile::tempdir().unwrap();
        let start = t.path().join("start");
        let fehler = run_mit_timeout(
            &exe,
            &args,
            Duration::from_millis(700),
            &[(MODUS, "eltern"), (MARKE, start.to_str().unwrap())],
        )
        .unwrap_err();
        assert!(fehler.contains("Zeitlimit"), "{fehler}");
        assert!(start.is_file());
        std::thread::sleep(Duration::from_secs(2));
        assert!(!start.with_extension("fertig").exists());
    }
}
