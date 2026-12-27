"""Tests the installed tray, MCP handshake, desktop launcher and authenticated server boundary on Xvfb."""

import http.client
import json
import os
from pathlib import Path
import subprocess
import time

import dbus


def warten(bedingung, beschreibung):
    """Wait for an external process or D-Bus service to acknowledge its state."""
    ende = time.monotonic() + 30
    while time.monotonic() < ende:
        if bedingung():
            return
        time.sleep(0.1)
    raise RuntimeError(beschreibung)


def fenster_offen():
    return subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--name", "^Kalnor$"],
        stdout=subprocess.DEVNULL, check=False,
    ).returncode == 0


def pruefen():
    daten = Path.home() / "synthetische-daten"
    daten.mkdir()
    os.environ["KALNOR_DATA"] = str(daten)
    runtime_dir = daten / "run"
    runtime_dir.mkdir(mode=0o700)
    os.environ["XDG_RUNTIME_DIR"] = str(runtime_dir)
    konfig = daten / "desktop.json"
    konfig.write_text(json.dumps({"desktop_bedienen": True}))
    anfrage = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-03-26"}}
    aus = subprocess.run(["kalnor-desktop-mcp", "--config", konfig], input=json.dumps(anfrage) + "\n",
                         text=True, capture_output=True, timeout=15)
    assert aus.returncode == 0, aus.stderr
    assert json.loads(aus.stdout)["result"]["serverInfo"]["name"] == "kalnor-desktop-mcp"

    bus = dbus.SessionBus()
    watcher_name = "org.kde.StatusNotifierWatcher"
    watcher = subprocess.Popen(["status-notifier-watcher"])
    try:
        warten(lambda: bus.name_has_owner(watcher_name), "StatusNotifierWatcher fehlt")
        obj = bus.get_object(watcher_name, "/StatusNotifierWatcher")
        # A panel registers a host before Electron advertises its status item.
        host = f"org.kde.StatusNotifierHost-{os.getpid()}"
        bus.request_name(host)
        dbus.Interface(obj, watcher_name).RegisterStatusNotifierHost(host)
        eigenschaften = dbus.Interface(obj, "org.freedesktop.DBus.Properties")
        warten(lambda: eigenschaften.Get(watcher_name, "IsStatusNotifierHostRegistered"),
               "Testpanel ist nicht am Watcher registriert")
        def symbole():
            return eigenschaften.Get(watcher_name, "RegisteredStatusNotifierItems")
        runtime = "/usr/lib/kalnor/electron/electron"
        shell = "/usr/share/kalnor/desktop-shell"
        tray = subprocess.Popen([runtime, shell, "--tray"])
        try:
            warten(lambda: len(symbole()) == 1, "Kalnor hat kein Tray-Symbol registriert")
            assert not fenster_offen(), "Tray-Start hat ein Fenster geöffnet"
            dienst, _, pfad = str(symbole()[0]).partition("/")
            objekt = bus.get_object(dienst, "/" + pfad if pfad else "/StatusNotifierItem")
            menuepfad = dbus.Interface(objekt, "org.freedesktop.DBus.Properties").Get(
                "org.kde.StatusNotifierItem", "Menu"
            )
            menue = dbus.Interface(bus.get_object(dienst, menuepfad), "com.canonical.dbusmenu")
            _, baum = menue.GetLayout(0, -1, ["label"])
            eintraege = {str(k[1].get("label", "")).replace("_", ""): k[0] for k in baum[2]}
            assert {"Desktop-App öffnen", "Im Browser öffnen", "Desktop beenden"} <= eintraege.keys()

            subprocess.run(["gio", "launch", "/usr/share/applications/kalnor.desktop"], check=True)
            warten(fenster_offen, "Desktop-Eintrag hat kein Kalnor-Fenster geöffnet")
            assert len(symbole()) == 1, "Zweiter Starter hat ein weiteres Tray-Symbol registriert"
            port = daten / "web/port"
            warten(port.exists, "Lokaler Kalnor-Dienst fehlt")
            conn = http.client.HTTPConnection("127.0.0.1", int(port.read_text().strip()), timeout=3)
            try:
                conn.request("GET", "/", headers={"Host": f"kalnor.localhost:{conn.port}"})
                assert conn.getresponse().status == 401, "Unangemeldeter Zugriff wurde nicht abgewiesen"
            finally:
                conn.close()
            menue.Event(eintraege["Desktop beenden"], "clicked", dbus.Int32(0), dbus.UInt32(0))
            tray.wait(timeout=10)
            warten(lambda: not symbole(), "Beendetes Kalnor-Symbol noch im Tray")
        finally:
            if tray.poll() is None:
                tray.terminate()
                tray.wait(timeout=10)
    finally:
        watcher.terminate()
        watcher.wait(timeout=10)


if __name__ == "__main__":
    pruefen()
