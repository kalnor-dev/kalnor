#!/usr/bin/env python3
"""Installiert das kanonische Kalnor-Wallpaper auf Desktop-Systemen."""

import ctypes
import os
import platform
import shutil
import subprocess
import sys
from pathlib import Path


WALLPAPER_NAME = "05-crystalline-neural-network-4k.png"


def source_path(repo: Path) -> Path:
    return repo / "public" / "ressourcen" / "assets" / WALLPAPER_NAME


def target_path(system: str, home: Path) -> Path:
    if system == "Windows":
        return home / "Pictures" / "Wallpapers" / WALLPAPER_NAME
    return home / ".local" / "share" / "wallpapers" / WALLPAPER_NAME


def install(source: Path, target: Path) -> None:
    if not source.is_file():
        raise FileNotFoundError(f"Wallpaper fehlt: {source}")
    target.parent.mkdir(parents=True, exist_ok=True)
    if not target.is_file() or source.read_bytes() != target.read_bytes():
        shutil.copy2(source, target)


def apply_windows(target: Path) -> None:
    import winreg

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER,
                        r"Control Panel\Desktop", 0,
                        winreg.KEY_SET_VALUE) as key:
        winreg.SetValueEx(key, "WallpaperStyle", 0, winreg.REG_SZ, "10")
        winreg.SetValueEx(key, "TileWallpaper", 0, winreg.REG_SZ, "0")

    spi_set_desktop_wallpaper = 20
    flags = 0x01 | 0x02
    ok = ctypes.windll.user32.SystemParametersInfoW(
        spi_set_desktop_wallpaper, 0, str(target), flags)
    if not ok:
        raise ctypes.WinError()


def apply_kde(target: Path) -> None:
    command = shutil.which("plasma-apply-wallpaperimage")
    if not command:
        raise RuntimeError("plasma-apply-wallpaperimage fehlt")
    subprocess.run([command, str(target)], check=True)


def main() -> int:
    repo = (Path(sys.argv[1]).resolve() if len(sys.argv) > 1
            else Path(__file__).resolve().parents[2])
    system = platform.system()
    if system not in ("Windows", "Linux"):
        print(f"Wallpaper: Plattform {system} nicht unterstuetzt")
        return 0

    source = source_path(repo)
    target = target_path(system, Path.home())
    install(source, target)
    if system == "Windows":
        apply_windows(target)
    else:
        apply_kde(target)
    print(f"Wallpaper: {target}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
