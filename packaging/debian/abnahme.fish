#!/usr/bin/env fish
# Runs only in the isolated acceptance container.
set -l alt (dpkg-deb -f /tmp/alt.deb Version); or exit 1
set -l neu (dpkg-deb -f /tmp/neu.deb Version); or exit 1
dpkg --compare-versions "$alt" lt "$neu"; or exit 1
set -l daten /home/testnutzer/vor-upgrade
set -l pruefsumme
for paket in /tmp/alt.deb /tmp/neu.deb
    apt-get install -y --no-install-recommends $paket; or exit 1
    test (dpkg-query -W -f '${Version}' kalnor) = (dpkg-deb -f $paket Version); or exit 1
    kalnor --version; or exit 1
    desktop-file-validate /usr/share/applications/kalnor.desktop; or exit 1
    if test $paket = /tmp/alt.deb
        runuser -u testnutzer -- env KALNOR_DATA=$daten kalnor chat </dev/null; or exit 1
        set pruefsumme (sha256sum $daten/ledger.sqlite); or exit 1
    else
        test "$pruefsumme" = (sha256sum $daten/ledger.sqlite); or exit 1
    end
end
test -x /usr/bin/pw-record; and test -x /usr/lib/kalnor/whisper-cli; or exit 1
set -l voice /usr/share/kalnor/voice
set -l sha (python3 -c 'import json; print(json.load(open("/usr/share/kalnor/voice/modell.json"))["sha256"])'); or exit 1
echo "$sha  $voice/ggml-base-q5_1.bin" | sha256sum --check; or exit 1
set -l transkript /home/testnutzer/diktat
runuser -u testnutzer -- /usr/lib/kalnor/whisper-cli -ng -l auto -t 4 -m $voice/ggml-base-q5_1.bin \
    -f /opt/test/stimme.wav -otxt -of $transkript >/dev/null; or exit 1
grep -iq 'Berlin' $transkript.txt; or exit 1
set -l defekte_dateien (dpkg -V kalnor); or exit 1
test (count $defekte_dateien) -eq 0; or exit 1
test -u /usr/lib/kalnor/electron/chrome-sandbox; or exit 1
set -l units /usr/lib/systemd/user
test -f $units/graphical-session.target.wants/kalnor-tray-login.service; and test -f $units/kalnor-web.service.wants/kalnor-tray.service; or exit 1
runuser -u testnutzer -- kalnor-desktop-mcp </dev/null
test $status -eq 2; or exit 1
runuser -u testnutzer -- xvfb-run -a dbus-run-session -- python3 /rezept/desktop_test.py; or exit 1
apt-get remove -y kalnor; or exit 1
for datei in /usr/lib/kalnor/whisper-cli $voice/ggml-base-q5_1.bin /usr/bin/kalnor /usr/bin/kalnor-desktop-mcp /usr/share/applications/kalnor.desktop /usr/lib/kalnor/electron/electron
    test ! -e $datei; or exit 1
end
echo "Debian amd64: Installation, Upgrade, CLI, lokales Diktat, Desktop-MCP, Menü, Tray und Deinstallation geprüft."
