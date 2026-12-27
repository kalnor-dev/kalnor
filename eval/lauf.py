#!/usr/bin/env python3
"""Runner der Kalnor-Messreihe: Aufgaben x Harnesses, ohne Abhaengigkeiten.

Aufruf (isoliert): python3 -I eval/lauf.py --harness kalnor-kette,codex --trocken
Siehe eval/README.md.
"""
import argparse
import concurrent.futures
import datetime
import json
import os
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time

EVAL = os.path.dirname(os.path.abspath(__file__))
AUFGABEN = os.path.join(EVAL, "aufgaben")
ERGEBNISSE = os.path.join(EVAL, "ergebnisse")
GIT = ["git", "-c", "user.name=eval", "-c", "user.email=eval@localhost", "-c", "commit.gpgsign=false"]
HARNESSES = ["kalnor-kette", "kalnor-run", "claude-code", "codex", "opencode", "fake-referenz", "fake-commit", "fake-nichts"]
run_id_zeile = "run: "


def kuerze(text, n=600):
    text = (text or "").strip()
    return text if len(text) <= n else "..." + text[-n:]


def lade_aufgaben(nur=None):
    ids = sorted(d for d in os.listdir(AUFGABEN) if os.path.isfile(os.path.join(AUFGABEN, d, "meta.json")))
    if nur:
        unbekannt = [i for i in nur if i not in ids]
        if unbekannt:
            sys.exit(f"unbekannte Aufgaben: {', '.join(unbekannt)}")
        ids = [i for i in ids if i in nur]
    aufgaben = []
    for i in ids:
        d = os.path.join(AUFGABEN, i)
        with open(os.path.join(d, "meta.json"), encoding="utf-8") as f:
            meta = json.load(f)
        with open(os.path.join(d, "auftrag.md"), encoding="utf-8") as f:
            meta["auftrag"] = f.read().strip()
        meta["dir"] = d
        aufgaben.append(meta)
    return aufgaben


# ------------------------------------------------------------------ Prozesse

def starte(argv, cwd, zeitlimit, stdin_text=None, env=None):
    """Startet argv in eigener Prozessgruppe. Gibt (exit, stdout, stderr, dauer, zeitlimit) zurueck."""
    t0 = time.monotonic()
    try:
        p = subprocess.Popen(
            argv, cwd=cwd, env=env, text=True, errors="replace", start_new_session=True,
            stdin=subprocess.PIPE if stdin_text is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except OSError as e:
        return 127, "", f"Start fehlgeschlagen: {e}", 0.0, False
    abgelaufen = False
    try:
        out, err = p.communicate(stdin_text, timeout=zeitlimit)
    except subprocess.TimeoutExpired:
        abgelaufen = True
        _beende_gruppe(p)
        out, err = p.communicate()
    else:
        _beende_gruppe(p, nur_aufraeumen=True)
    return p.returncode, out or "", err or "", time.monotonic() - t0, abgelaufen


def _beende_gruppe(p, nur_aufraeumen=False):
    try:
        os.killpg(p.pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    if nur_aufraeumen:
        return
    for _ in range(50):
        if p.poll() is not None:
            break
        time.sleep(0.1)
    try:
        os.killpg(p.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def git_start(kopie):
    subprocess.run(GIT + ["init", "-b", "main"], cwd=kopie, check=True, capture_output=True)
    subprocess.run(GIT + ["add", "-A"], cwd=kopie, check=True, capture_output=True)
    subprocess.run(GIT + ["commit", "-m", "start"], cwd=kopie, check=True, capture_output=True)
    subprocess.run(GIT + ["tag", "eval-start"], cwd=kopie, check=True, capture_output=True)


def neue_kopie(aufgabe, tmp, name):
    ziel = os.path.join(tmp, name)
    shutil.copytree(os.path.join(aufgabe["dir"], "repo"), ziel)
    return ziel


def diff_sichern(aufgabe, kopie, tmp):
    """Ermittelt den Diff in einer eigenen Sandbox ohne Git-Konfiguration des Harness."""
    if os.path.islink(kopie) or not os.path.isdir(kopie):
        raise ValueError("Ungueltige Arbeitskopie")
    argv, env = pruef_sandbox(aufgabe, kopie)
    with tempfile.TemporaryFile(dir=tmp) as diff, tempfile.TemporaryFile(dir=tmp) as fehler:
        r = subprocess.run(argv, cwd="/", env=env, stdin=subprocess.DEVNULL,
                           timeout=120, stdout=diff, stderr=fehler)
        if r.returncode:
            fehler.seek(0)
            raise RuntimeError("Diff-Sandbox: " + fehler.read(1024).decode("utf-8", "replace"))
        diff.seek(0)
        return diff.read().decode("utf-8", "surrogateescape")


def diff_zeilen(diff):
    return sum(1 for z in diff.splitlines()
               if (z.startswith("+") and not z.startswith("+++")) or (z.startswith("-") and not z.startswith("---")))


# ------------------------------------------------------------------ Pruefung

def pruef_sandbox(aufgabe, kopie=None, zeitlimit=120):
    """Bindet entweder den Arbeitsbaum oder die verdeckten Tests nur lesend ein.

    Schreibzugriffe bleiben im privaten tmpfs, auch ueber Links aus dem Diff.
    """
    env = dict(PATH="/usr/bin:/bin", HOME="/tmp/home", LANG="C.UTF-8",
               CARGO_NET_OFFLINE="true", PYTHONDONTWRITEBYTECODE="1",
               CARGO_TERM_COLOR="never", CI="1")
    argv = [
        "/usr/bin/bwrap", "--unshare-all", "--unshare-user", "--disable-userns",
        "--new-session", "--die-with-parent", "--cap-drop", "ALL",
        "--ro-bind", "/usr", "/usr", "--ro-bind", "/bin", "/bin",
        "--ro-bind", "/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64",
        "--proc", "/proc", "--dev", "/dev", "--remount-ro", "/dev",
        "--size", str(1024**3), "--tmpfs", "/tmp", "--dir", "/tmp/home",
        "--ro-bind", os.path.join(aufgabe["dir"], "repo"), "/vorlage",
        "--ro-bind", kopie or os.path.join(aufgabe["dir"], "pruefung"), "/arbeit" if kopie else "/tests",
        "--ro-bind", os.path.join(EVAL, "pruefstart.py"), "/pruefstart.py",
        "--remount-ro", "/", "--chdir", "/tmp", "--",
        "/usr/bin/prlimit", "--core=0", "--nofile=512", "--nproc=4096",
        f"--cpu={max(1, zeitlimit)}", f"--as={4 * 1024**3}", f"--fsize={128 * 1024**2}",
        "--", "/usr/bin/python3", "-I", "/pruefstart.py",
    ]
    if kopie:
        argv.append("--diff")
    return argv, env


def pruefe(aufgabe, diff, tmp, zeitlimit=600):
    """Isoliert schon git apply. Kein Rueckfall auf Host-Ausfuehrung bei Fehlern."""
    argv, env = pruef_sandbox(aufgabe, zeitlimit=zeitlimit)
    # Kein unbeschraenktes communicate() auf Modell-Ausgaben. Die Ausgabe
    # unterliegt wie andere Dateien dem harten prlimit der Sandbox.
    with tempfile.TemporaryFile(dir=tmp) as ausgabe:
        try:
            r = subprocess.run(argv, cwd="/", env=env, input=diff.encode("utf-8", "surrogateescape"),
                               timeout=zeitlimit, stdout=ausgabe, stderr=subprocess.STDOUT)
        except subprocess.TimeoutExpired:
            return False, -1, "Pruefung: Zeitlimit"
        except OSError as e:
            return False, -1, f"Pruef-Sandbox konnte nicht starten: {e}"
        ausgabe.seek(0)
        text = ausgabe.read(1024**2).decode("utf-8", "replace")
    return r.returncode == 0, r.returncode, text


# ------------------------------------------------------------------ Adapter

class Kontext:
    def __init__(self, aufgabe, kopie, args):
        self.aufgabe = aufgabe
        self.kopie = kopie
        self.args = args
        self.auftrag = aufgabe["auftrag"]


def extra(args, name):
    return shlex.split(args.extra.get(name, ""))


def adapter_kalnor_kette(k):
    return dict(argv=[k.args.kalnor_bin, "chain", "run", "--cwd", k.kopie, "--route", "auto"]
                + extra(k.args, "kalnor-kette") + ["--", k.auftrag])


def adapter_kalnor_run(k):
    a = k.args
    if not a.run_backend:
        sys.exit("kalnor-run braucht --run-backend (z. B. deepseek, kimi, local, claude, codex)")
    argv = [a.kalnor_bin, "run", "--cwd", k.kopie, "--backend", a.run_backend, "--access", a.run_zugriff]
    if a.run_modell:
        argv += ["--model", a.run_modell]
    if a.run_klasse:
        argv += ["--class", a.run_klasse]
    return dict(argv=argv + extra(a, "kalnor-run") + ["--", k.auftrag])


def adapter_claude(k):
    a = k.args
    argv = [a.claude_bin, "-p", "--permission-mode", "acceptEdits", "--output-format", "json", "--no-session-persistence"]
    if a.claude_tools:
        argv += ["--allowedTools", a.claude_tools]
    if a.claude_modell:
        argv += ["--model", a.claude_modell]
    # Prompt ueber stdin: --allowedTools ist variadisch und wuerde ein Positional verschlucken.
    return dict(argv=argv + extra(a, "claude-code"), stdin=k.auftrag)


def adapter_codex(k):
    a = k.args
    argv = [a.codex_bin, "exec", "--sandbox", "workspace-write", "--skip-git-repo-check", "--ephemeral", "--json", "-C", k.kopie]
    if a.codex_modell:
        argv += ["--model", a.codex_modell]
    return dict(argv=argv + extra(a, "codex") + ["-"], stdin=k.auftrag)


def adapter_opencode(k):
    a = k.args
    argv = [a.opencode_bin, "run", "--auto", "--format", "json", "--archived"]
    if a.opencode_modell:
        argv += ["--model", a.opencode_modell]
    return dict(argv=argv + extra(a, "opencode") + [k.auftrag])


def adapter_fake_referenz(k):
    return dict(argv=["git", "apply", "--whitespace=nowarn", os.path.join(k.aufgabe["dir"], "referenz.patch")])


def adapter_fake_commit(k):
    """Wie fake-referenz, committet aber auf einem neuen Branch (wie Agenten mit Git-Regeln)."""
    patch = os.path.join(k.aufgabe["dir"], "referenz.patch")
    return dict(argv=["sh", os.path.join(EVAL, "fake_commit.sh"), patch])


def adapter_fake_nichts(k):
    return dict(argv=["true"])


ADAPTER = {
    "kalnor-kette": adapter_kalnor_kette,
    "kalnor-run": adapter_kalnor_run,
    "claude-code": adapter_claude,
    "codex": adapter_codex,
    "opencode": adapter_opencode,
    "fake-referenz": adapter_fake_referenz,
    "fake-commit": adapter_fake_commit,
    "fake-nichts": adapter_fake_nichts,
}


# ------------------------------------------------------------------ Nachlauf je Harness

def json_laden(text):
    try:
        return json.loads(text)
    except (ValueError, TypeError):
        return None


def zahlen_suche(obj, teile):
    """Summiert alle numerischen Werte, deren Schluessel einen der Teilstrings enthaelt (rekursiv)."""
    summe, gefunden = 0.0, False
    if isinstance(obj, dict):
        for key, wert in obj.items():
            if isinstance(wert, (int, float)) and not isinstance(wert, bool) and any(t in key.lower() for t in teile):
                summe += wert
                gefunden = True
            else:
                s, g = zahlen_suche(wert, teile)
                summe, gefunden = summe + s, gefunden or g
    elif isinstance(obj, list):
        for x in obj:
            s, g = zahlen_suche(x, teile)
            summe, gefunden = summe + s, gefunden or g
    return summe, gefunden


def nachlauf_kalnor(k, ergebnis, einzel):
    """run_id aus 'run: <id>' (stderr), Aenderungen mit apply uebernehmen, Kosten aus status/report."""
    bin_ = k.args.kalnor_bin
    run_id = None
    for zeile in ergebnis["stderr"].splitlines():
        if zeile.startswith(run_id_zeile):
            run_id = zeile[len(run_id_zeile):].strip().split()[0]
            break
    info = {"harness_run_id": run_id}
    if not run_id:
        info["nachlauf_fehler"] = "keine run_id in stderr gefunden"
        return info
    code, out, err, _, _ = starte([bin_, "apply", run_id, "--json"], k.kopie, 120)
    info["apply_exit"] = code
    if code != 0:
        info["nachlauf_fehler"] = f"apply Exit {code}: {kuerze(out + err, 300)}"
    if einzel == "kette":
        code, out, err, _, _ = starte([bin_, "chain", "status", run_id, "--json"], k.kopie, 120)
        status = json_laden(out)
        if isinstance(status, dict):
            kosten = status.get("cost") or {}
            micro = kosten.get("reported_micro_usd")
            if micro is None:
                micro = kosten.get("known_micro_usd")
            if micro is not None:
                info["kosten_usd"] = micro / 1e6
            info["kosten_roh"] = kosten
            info["urteil"] = (status.get("ready") or {}).get("verdict") if isinstance(status.get("ready"), dict) else None
    else:
        code, out, err, _, _ = starte([bin_, "report", "--run", run_id, "--json"], k.kopie, 120)
        rep = json_laden(out)
        if rep is not None:
            usd, g = zahlen_suche(rep, ["micro_usd"])
            if g:
                info["kosten_usd"] = usd / 1e6
            else:
                usd, g = zahlen_suche(rep, ["cost_usd", "usd"])
                if g:
                    info["kosten_usd"] = usd
            tin, g1 = zahlen_suche(rep, ["input_tokens", "tokens_in"])
            tout, g2 = zahlen_suche(rep, ["output_tokens", "tokens_out"])
            if g1:
                info["tokens_ein"] = int(tin)
            if g2:
                info["tokens_aus"] = int(tout)
    return info


def nachlauf_claude(k, ergebnis):
    daten = json_laden(ergebnis["stdout"])
    info = {}
    if isinstance(daten, dict):
        if isinstance(daten.get("total_cost_usd"), (int, float)):
            info["kosten_usd"] = daten["total_cost_usd"]
        u = daten.get("usage") or {}
        ein = sum(u.get(x, 0) or 0 for x in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))
        if u:
            info["tokens_ein"] = ein
            info["tokens_aus"] = u.get("output_tokens", 0)
        info["turns"] = daten.get("num_turns")
        if daten.get("is_error"):
            info["nachlauf_fehler"] = kuerze(str(daten.get("result")), 300)
    return info


def nachlauf_codex(k, ergebnis):
    """Summiert usage aus den 'turn.completed'-Ereignissen der JSONL-Ausgabe (best effort)."""
    ein = aus = 0
    gefunden = False
    for zeile in ergebnis["stdout"].splitlines():
        ev = json_laden(zeile)
        if isinstance(ev, dict) and ev.get("type") == "turn.completed" and isinstance(ev.get("usage"), dict):
            ein += ev["usage"].get("input_tokens", 0) or 0
            aus += ev["usage"].get("output_tokens", 0) or 0
            gefunden = True
    return {"tokens_ein": int(ein), "tokens_aus": int(aus)} if gefunden else {}


def nachlauf(name, k, ergebnis):
    if name == "kalnor-kette":
        return nachlauf_kalnor(k, ergebnis, "kette")
    if name == "kalnor-run":
        return nachlauf_kalnor(k, ergebnis, "run")
    if name == "claude-code":
        return nachlauf_claude(k, ergebnis)
    if name == "codex":
        return nachlauf_codex(k, ergebnis)
    return {}


# ------------------------------------------------------------------ ein Lauf

def fuehre_aus(aufgabe, name, args, lauf_dir):
    k_tmp = tempfile.mkdtemp(prefix="eval-")
    basis = f"{aufgabe['id']}__{name}"
    zeile = dict(aufgabe=aufgabe["id"], harness=name, sprache=aufgabe["sprache"], art=aufgabe["art"], stufe=aufgabe["stufe"])
    try:
        kopie = neue_kopie(aufgabe, k_tmp, "arbeit")
        git_start(kopie)
        k = Kontext(aufgabe, kopie, args)
        spec = ADAPTER[name](k)
        code, out, err, dauer, abgelaufen = starte(spec["argv"], kopie, args.zeitlimit, spec.get("stdin"))
        ergebnis = dict(stdout=out, stderr=err)
        info = nachlauf(name, k, ergebnis)
        diff = diff_sichern(aufgabe, kopie, k_tmp)
        for ext, inhalt in (("diff", diff), ("out", out), ("err", err)):
            with open(os.path.join(lauf_dir, "logs", f"{basis}.{ext}"), "w", encoding="utf-8", errors="replace") as f:
                f.write(inhalt)
        erfolg, pcode, ptext = pruefe(aufgabe, diff, k_tmp, args.pruef_zeitlimit)
        with open(os.path.join(lauf_dir, "logs", f"{basis}.pruefung"), "w", encoding="utf-8", errors="replace") as f:
            f.write(ptext)
        fehler = ""
        if not erfolg:
            fehler = kuerze(ptext, 400)
        if abgelaufen:
            fehler = "Harness-Zeitlimit; " + fehler
        elif code != 0:
            fehler = f"Harness Exit {code}: {kuerze(err, 300)}; " + fehler
        zeile.update(erfolg=erfolg, dauer_s=round(dauer, 1), exit=code, zeitlimit=abgelaufen, diff_zeilen=diff_zeilen(diff),
                     kosten_usd=info.pop("kosten_usd", None), tokens_ein=info.pop("tokens_ein", None),
                     tokens_aus=info.pop("tokens_aus", None), pruef_exit=pcode, fehler=fehler.strip())
        zeile.update(info)
    except Exception as e:  # ein defekter Lauf darf die Reihe nicht abbrechen
        zeile.update(erfolg=False, dauer_s=0.0, exit=None, zeitlimit=False, diff_zeilen=0, kosten_usd=None,
                     tokens_ein=None, tokens_aus=None, fehler=f"Runner-Fehler: {type(e).__name__}: {e}")
    finally:
        if not args.behalte:
            shutil.rmtree(k_tmp, ignore_errors=True)
    return zeile


def befehl_anzeige(name, args):
    """Befehl mit Platzhaltern <kopie> und <auftrag> (fuer Trockenlauf und lauf.json)."""
    meta = dict(id="x", sprache="", art="", stufe=0, auftrag="<auftrag>", dir="<aufgabe>")
    spec = ADAPTER[name](Kontext(meta, "<kopie>", args))
    text = shlex.join(spec["argv"])
    return text + (" (Auftrag ueber stdin)" if spec.get("stdin") else "")


def parse_args(argv):
    p = argparse.ArgumentParser(prog="lauf.py", description="Kalnor-Messreihe: Aufgaben x Harnesses")
    p.add_argument("--harness", required=True, help=f"Liste, kommagetrennt. Moeglich: {', '.join(HARNESSES)}")
    p.add_argument("--nur", help="nur diese Aufgaben-IDs (kommagetrennt)")
    p.add_argument("--max-laeufe", type=int, help="hoechstens N Laeufe (Aufgabe x Harness) insgesamt")
    p.add_argument("--trocken", action="store_true", help="nur anzeigen, was liefe")
    p.add_argument("--zeitlimit", type=int, default=900, help="Sekunden je Harness-Lauf (Standard 900)")
    p.add_argument("--pruef-zeitlimit", type=int, default=600, help="Sekunden je versteckter Pruefung")
    p.add_argument("--parallel", type=int, default=1, help="gleichzeitige Laeufe (Standard 1)")
    p.add_argument("--lauf", default=None, help="Name des Laufs (Standard: Uhrzeit)")
    p.add_argument("--ergebnisse", default=ERGEBNISSE, help="Basisordner der Ergebnisse")
    p.add_argument("--behalte", action="store_true", help="Temp-Verzeichnisse nicht loeschen (Fehlersuche)")
    p.add_argument("--extra", action="append", default=[], metavar="HARNESS=ARGS",
                   help="zusaetzliche Argumente fuer einen Harness-Befehl, z. B. --extra 'kalnor-kette=--budget-equiv-usd 2'")
    g = p.add_argument_group("Adapter")
    g.add_argument("--kalnor-bin", default="kalnor")
    g.add_argument("--claude-bin", default="claude")
    g.add_argument("--codex-bin", default="codex")
    g.add_argument("--opencode-bin", default="opencode")
    g.add_argument("--claude-modell")
    g.add_argument("--codex-modell")
    g.add_argument("--opencode-modell", help="Format provider/modell")
    g.add_argument("--claude-tools", default="Bash,Edit,Write,Read,Glob,Grep",
                   help="Wert fuer --allowedTools von claude; leer = nichts ausser acceptEdits")
    g.add_argument("--run-backend", help="kalnor-run: Backend (claude|codex|deepseek|kimi|local)")
    g.add_argument("--run-modell", help="kalnor-run: Modell")
    g.add_argument("--run-klasse", help="kalnor-run: --class (z. B. external fuer deepseek/kimi)")
    g.add_argument("--run-zugriff", default="exec", choices=["write", "exec"],
                   help="kalnor-run: --access (Standard exec: der Agent darf Tests ausfuehren, wie claude-code und codex)")
    a = p.parse_args(argv)
    a.extra = dict(e.split("=", 1) for e in a.extra if "=" in e)
    a.harnesses = [h for h in a.harness.split(",") if h]
    for h in a.harnesses:
        if h not in ADAPTER:
            p.error(f"unbekannter Harness: {h}")
    return a


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    aufgaben = lade_aufgaben([x for x in args.nur.split(",") if x] if args.nur else None)
    paare = [(a, h) for a in aufgaben for h in args.harnesses]
    if args.max_laeufe is not None:
        paare = paare[: args.max_laeufe]
    if args.trocken:
        print(f"Trockenlauf: {len(paare)} Laeufe, Zeitlimit {args.zeitlimit}s je Lauf")
        for a, h in paare:
            print(f"- {a['id']} [{a['sprache']}, {a['art']}, Stufe {a['stufe']}] x {h}: {befehl_anzeige(h, args)}")
        return 0
    name = args.lauf or datetime.datetime.now().strftime("%H%M%S")
    basis = os.path.join(args.ergebnisse, f"{datetime.date.today().isoformat()}-{name}")
    lauf_dir, n = basis, 1
    while os.path.exists(lauf_dir):
        n += 1
        lauf_dir = f"{basis}-{n}"
    os.makedirs(os.path.join(lauf_dir, "logs"))
    with open(os.path.join(lauf_dir, "lauf.json"), "w", encoding="utf-8") as f:
        json.dump(dict(gestartet=datetime.datetime.now().isoformat(timespec="seconds"), harnesses=args.harnesses,
                       aufgaben=[a["id"] for a in aufgaben], zeitlimit=args.zeitlimit, parallel=args.parallel,
                       adapter={h: befehl_anzeige(h, args) for h in args.harnesses}),
                  f, ensure_ascii=False, indent=2)
    sperre = threading.Lock()
    pfad = os.path.join(lauf_dir, "ergebnisse.jsonl")
    print(f"Ergebnisse: {pfad} ({len(paare)} Laeufe)", file=sys.stderr)

    def job(paar):
        a, h = paar
        z = fuehre_aus(a, h, args, lauf_dir)
        with sperre:
            with open(pfad, "a", encoding="utf-8") as f:
                f.write(json.dumps(z, ensure_ascii=False) + "\n")
            print(f"{'OK  ' if z['erfolg'] else 'FAIL'} {a['id']} x {h} ({z['dauer_s']}s)", file=sys.stderr)
        return z

    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.parallel)) as ex:
        list(ex.map(job, paare))
    auswertung = os.path.join(EVAL, "auswertung.py")
    subprocess.run([sys.executable, "-I", auswertung, lauf_dir])
    return 0


if __name__ == "__main__":
    sys.exit(main())
