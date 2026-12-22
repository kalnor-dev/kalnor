"""Startet nur innerhalb der Eval-Sandbox, jeweils fuer Diff oder Pruefung."""
import os
import shutil
import subprocess
import sys


def diff_sichern():
    """Nutzt ausschliesslich das frische Git-Verzeichnis der Vorlage.

    Branches und Commits des Harness veraendern die Vergleichsbasis nicht.
    Hooks und Filter aus dessen .git/config werden nicht ausgefuehrt.
    """
    ausgeschlossen = [".kalnor", ".claude", ".codex", ".opencode", ".pruefung"]
    spec = ["--", "."] + [f":(exclude){a}" for a in ausgeschlossen]
    subprocess.run(["git", "init", "-q"], check=True)
    subprocess.run(["git", "add", "-A"] + spec, check=True)
    basis = subprocess.check_output(["git", "write-tree"], text=True).strip()
    git = ["git", "--git-dir=/tmp/projekt/.git", "--work-tree=/arbeit"]
    os.chdir("/arbeit")
    subprocess.run(git + ["add", "-A"] + spec, check=True)
    os.execv("/usr/bin/git", git + ["diff", "--cached", "--binary", basis] + spec)


def main():
    """Ermittelt den Diff oder wendet ihn in einem separaten tmpfs an."""
    shutil.copytree("/vorlage", "/tmp/projekt")
    os.chdir("/tmp/projekt")
    if sys.argv[1:] == ["--diff"]:
        diff_sichern()
    r = subprocess.run(["git", "apply", "--allow-empty", "--whitespace=nowarn", "-"])
    if r.returncode:
        sys.exit("Diff nicht anwendbar")
    shutil.copytree("/tests", ".pruefung")
    os.execl("/usr/bin/bash", "bash", ".pruefung/pruefe.sh")


if __name__ == "__main__":
    main()
