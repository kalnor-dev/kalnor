"""Erstellt aus den produktiven Build-Eingaben ein lokales Arch-Quellpaket."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import shutil
import subprocess
import sys
import tarfile
import time
import tempfile
import tomllib
from typing import BinaryIO, Iterator
from urllib.request import urlopen


@contextmanager
def quelldatei(pfad: Path) -> Iterator[BinaryIO]:
    """Liest regulaere Dateien am angegebenen Pfad ohne Umleitung durch Symlinks."""
    def oeffnen(name: str, flags: int) -> int:
        return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)

    with open(pfad, "rb", opener=oeffnen) as datei:
        ziel = Path(f"/proc/self/fd/{datei.fileno()}").resolve(strict=True)
        if ziel != pfad or not stat.S_ISREG(os.fstat(datei.fileno()).st_mode):
            raise ValueError(f"Regulaere Quelldatei am erwarteten Pfad erforderlich: {pfad}")
        yield datei


def buildquellen(repo: Path) -> list[Path]:
    """Liest die Rust- und Webquellen des Arbeitsstands samt neuen Modulen."""
    muster = [
        ":(glob)crates/*/Cargo.toml",
        ":(glob)crates/*/build.rs",
        ":(glob)crates/*/src/**/*.rs",
        ":(glob)crates/kalnor/src/ui_check/*.mjs",
        ":(glob)schemas/*.json",
    ]
    for endung in ("js", "mjs", "css", "html", "woff2"):
        muster.append(f":(glob)crates/kalnor/src/web/**/*.{endung}")
    ausgabe = subprocess.check_output(
        ["git", "-C", repo, "ls-files", "-z", "--cached", "--others",
         "--exclude-standard", "--", *muster]
    )
    dateien = {Path(os.fsdecode(name)) for name in ausgabe.split(b"\0") if name}
    dateien = {pfad for pfad in dateien if (repo / pfad).exists()}
    # Nur die versionierten Standardwerte, die das CLI tatsaechlich einbettet.
    config = subprocess.check_output(
        ["git", "-C", repo, "ls-files", "-z", "--", ":(glob)config/*.json"]
    )
    dateien.update(Path(os.fsdecode(name)) for name in config.split(b"\0") if name)
    dateien.update(map(Path, (
        "Cargo.toml", "Cargo.lock", "LICENSE", "THIRD-PARTY-LICENSES", "docs/benutzerhandbuch.md", "docs/user-guide.md",
        "docs/lizenzen.md", "packaging/arch/kalnor.desktop",
        "packaging/voice/modell.json", "packaging/voice/whisper-model-LICENSE",
        "packaging/arch/kalnor-web.service",
        "packaging/arch/kalnor-tray.service", "packaging/arch/kalnor-tray-login.service",
        "crates/kalnor/src/web/i18n/de.json", "crates/kalnor/src/web/i18n/en.json",
        "crates/kalnor/src/web/schrift/OFL.txt", "crates/kalnor/src/web/vendor/xterm/LICENSE",
    )))
    shell = Path("desktop-shell")
    with quelldatei(repo / shell / "package.json") as datei:
        manifest = json.load(datei)
    for name in [*manifest["build"]["files"], "icon.png", "icon.svg"]:
        # Nur deklarierte Shell-Ressourcen auf der obersten Ebene.
        if name not in {"trayTemplate.png", "trayTemplate@2x.png", "tray.ico"} and not re.fullmatch(
            r"[a-z0-9-]+\.(?:js|json|css|html|png|svg)", name
        ):
            raise ValueError(f"Unerwartete Desktop-Ressource {name!r}")
        dateien.add(shell / name)
    return sorted(dateien)


def bereitstelle_modell(repo: Path, ziel: Path, quelle: dict[str, str]) -> None:
    """Prueft auch warme Modellcaches und veroeffentlicht nur vollstaendige Downloads."""
    from_url = quelle["url"]
    name = from_url.rsplit("/", 1)[-1]
    cache = repo / "target/voice-cache" / quelle["sha256"]
    cache.mkdir(parents=True, exist_ok=True)
    datei = cache / name

    def pruefe(pfad: Path) -> None:
        with quelldatei(pfad) as daten:
            if hashlib.file_digest(daten, "sha256").hexdigest() != quelle["sha256"]:
                raise ValueError(f"Ungueltige SHA-256 fuer das Sprachmodell: {pfad}")

    if datei.exists():
        pruefe(datei)
    else:
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            download = Path(tmp) / name
            with urlopen(from_url, timeout=90) as quelle_daten, download.open("xb") as daten:
                shutil.copyfileobj(quelle_daten, daten)
            pruefe(download)
            download.replace(datei)
    (ziel / name).symlink_to(datei)


def vorbereiten(repo: Path, ziel: Path, *, mit_modell: bool = False) -> None:
    """Bindet das erzeugte Archiv durch seine SHA-256 an ein eigenstaendiges PKGBUILD."""
    with quelldatei(repo / "Cargo.toml") as datei:
        version = tomllib.load(datei)["workspace"]["package"]["version"]
    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){2}", version):
        raise ValueError(f"Unerwartete Workspace-Version {version!r}")
    revision = int(os.environ.get("SOURCE_DATE_EPOCH", time.time()))
    if revision <= 0:
        raise ValueError("Die lokale Paketrevision muss positiv sein.")
    archiv = ziel / f"kalnor-{version}-1.{revision}.tar"
    with tarfile.open(archiv, "x") as tar:
        for relativ in buildquellen(repo):
            pfad = repo / relativ
            with quelldatei(pfad) as datei:
                info = tar.gettarinfo(fileobj=datei, arcname=str(Path("kalnor") / relativ))
                info.uid = info.gid = 0
                info.mtime = revision
                info.uname = info.gname = ""
                info.mode = 0o644
                tar.addfile(info, datei)
    with archiv.open("rb") as datei:
        sha256 = hashlib.file_digest(datei, "sha256").hexdigest()
    with quelldatei(repo / "packaging/arch/PKGBUILD.in") as datei:
        vorlage = datei.read().decode("utf-8")
    with quelldatei(repo / "packaging/voice/modell.json") as datei:
        modell = json.load(datei)
    if mit_modell:
        bereitstelle_modell(repo, ziel, modell)
    rezept = (vorlage.replace("@MODELL_URL@", modell["url"]).replace("@MODELL_SHA256@", modell["sha256"])
              .replace("@VERSION@", version)
              .replace("@REVISION@", str(revision)).replace("@SHA256@", sha256))
    (ziel / "PKGBUILD").write_text(rezept)
    shutil.copy2(repo / "packaging/arch/kalnor.install", ziel / "kalnor.install")
    print(f"Paketbau unter {ziel}")


if __name__ == "__main__":
    vorbereiten(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), mit_modell=True)
