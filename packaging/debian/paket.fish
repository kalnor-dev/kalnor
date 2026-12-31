#!/usr/bin/env fish
# Runs unprivileged in the Debian builder. Fresh extraction times invalidate stale local Cargo inputs.
cd /tmp; and tar -xmf /quellen.tar; and cd kalnor; or exit 1
test (dpkg --print-architecture) = amd64; or exit 1
set -l basis (python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])'); or exit 1
set -l revision (date +%s)
if set -q SOURCE_DATE_EPOCH; and test -n "$SOURCE_DATE_EPOCH"
    set revision $SOURCE_DATE_EPOCH
end
string match -rq '^[1-9][0-9]*$' -- $revision; or exit 1
set -l paketversion "$basis-1.$revision"; or exit 1
dpkg --validate-version $paketversion; or exit 1
set -l electron (python3 -c 'import json; print(json.load(open("desktop-shell/package.json"))["devDependencies"]["electron"])'); or exit 1
string match -rq '^[0-9]+\.[0-9]+\.[0-9]+$' -- $electron; or exit 1
set -l zip electron-v$electron-linux-x64.zip
set -l erwartet (string split -n ' ' < /rezept/electron-linux-x64.sha256)
if test (count $erwartet) != 2; or test "$erwartet[2]" != "$zip"
    echo "Missing verified SHA-256 for $zip" >&2
    exit 1
end
set -l download (mktemp -d /cache/electron.XXXXXXXX); or exit 1
if not test -f /cache/$zip
    curl -fsSL --retry 3 "https://github.com/electron/electron/releases/download/v$electron/$zip" -o $download/$zip; or exit 1
    pushd $download; and sha256sum --check /rezept/electron-linux-x64.sha256; and popd; or exit 1
    mv $download/$zip /cache/$zip; or exit 1
end
rmdir $download; or exit 1
pushd /cache; and sha256sum --check /rezept/electron-linux-x64.sha256; and popd; or exit 1
set -gx KALNOR_PAKET_ELECTRON /usr/lib/kalnor/electron/electron
cargo build --locked --release -p kalnor --bin kalnor -p kalnor-desktop --bin kalnor-desktop-mcp; or exit 1
test ($CARGO_TARGET_DIR/release/kalnor --version) = "kalnor $basis"; or exit 1
set -l pkg (mktemp -d); or exit 1
set -l modell $pkg/usr/share/kalnor/voice/ggml-base-q5_1.bin
set -l sha (python3 -c 'import json; print(json.load(open("packaging/voice/modell.json"))["sha256"])'); or exit 1
echo "$sha  /modell.bin" | sha256sum --check; or exit 1
install -Dm644 /modell.bin $modell; or exit 1
install -Dm644 -t $pkg/usr/share/kalnor/voice packaging/voice/modell.json; or exit 1
install -Dm755 /opt/whisper/whisper-cli $pkg/usr/lib/kalnor/whisper-cli; or exit 1
# Prove the packaged model loads on CPU and transcribes synthetic German speech.
$pkg/usr/lib/kalnor/whisper-cli -ng -l de -t 4 -m $modell -f /opt/whisper/smoketest.wav -otxt -of $pkg/transkript >/dev/null; or exit 1
grep -iq 'Berlin' $pkg/transkript.txt; or exit 1
rm $pkg/transkript.txt; or exit 1
set -l runtime $pkg/usr/lib/kalnor/electron
mkdir -p $pkg/DEBIAN $runtime; or exit 1
unzip -q /cache/$zip -d $runtime; or exit 1
chmod 4755 $runtime/chrome-sandbox; or exit 1
install -Dm755 -t $pkg/usr/bin $CARGO_TARGET_DIR/release/kalnor $CARGO_TARGET_DIR/release/kalnor-desktop-mcp; or exit 1
strip --strip-unneeded $pkg/usr/bin/kalnor $pkg/usr/bin/kalnor-desktop-mcp; or exit 1
install -Dm644 -t $pkg/usr/share/kalnor/desktop-shell desktop-shell/*; or exit 1
set -l units $pkg/usr/lib/systemd/user
install -Dm644 -t $units packaging/arch/kalnor-web.service packaging/arch/kalnor-tray.service packaging/arch/kalnor-tray-login.service; or exit 1
sed -i "s|/usr/lib/electron44/electron|$KALNOR_PAKET_ELECTRON|" $units/kalnor-tray.service; or exit 1
grep -Fq "ExecStart=$KALNOR_PAKET_ELECTRON " $units/kalnor-tray.service; or exit 1
mkdir -p $units/kalnor-web.service.wants $units/graphical-session.target.wants; or exit 1
ln -s ../kalnor-tray.service $units/kalnor-web.service.wants/kalnor-tray.service; or exit 1
ln -s ../kalnor-tray-login.service $units/graphical-session.target.wants/kalnor-tray-login.service; or exit 1
install -Dm644 packaging/arch/kalnor.desktop $pkg/usr/share/applications/kalnor.desktop; or exit 1
desktop-file-validate $pkg/usr/share/applications/kalnor.desktop; or exit 1
install -Dm644 desktop-shell/icon.svg $pkg/usr/share/icons/hicolor/scalable/apps/kalnor.svg; or exit 1
mkdir -p $pkg/usr/share/doc/kalnor $pkg/usr/share/licenses/kalnor; or exit 1
install -Dm644 -t $pkg/usr/share/licenses/kalnor LICENSE THIRD-PARTY-LICENSES docs/lizenzen.md crates/kalnor/src/web/schrift/OFL.txt packaging/voice/whisper-model-LICENSE; or exit 1
install -Dm644 crates/kalnor/src/web/vendor/xterm/LICENSE $pkg/usr/share/licenses/kalnor/xterm-LICENSE; or exit 1
# Debian slim retains the canonical copyright file in package documentation.
cat LICENSE THIRD-PARTY-LICENSES docs/lizenzen.md packaging/voice/whisper-model-LICENSE /opt/whisper/whisper-cpp-LICENSE crates/kalnor/src/web/schrift/OFL.txt crates/kalnor/src/web/vendor/xterm/LICENSE $runtime/LICENSE \
    > $pkg/usr/share/doc/kalnor/copyright; or exit 1
printf '\nElectron / Chromium third-party licenses: /usr/lib/kalnor/electron/LICENSES.chromium.html\n' \
    >> $pkg/usr/share/doc/kalnor/copyright; or exit 1
sed "s/@VERSION@/$paketversion/g" /rezept/control.in > $pkg/DEBIAN/control; or exit 1
printf '%s\n' \
    '#!/bin/sh' \
    'set -e' \
    'if [ "$1" = "configure" ]; then' \
    '  echo "Kalnor: Check existing data and version compatibility with: kalnor setup"' \
    'fi' \
    > $pkg/DEBIAN/postinst; or exit 1
chmod 0755 $pkg/DEBIAN/postinst; or exit 1
printf '%s\n' \
    '#!/bin/sh' \
    'set -e' \
    'if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then' \
    '  echo "Kalnor: User services and user data in your home directory remain untouched."' \
    '  echo "To stop services: systemctl --user stop kalnor-web.service kalnor-tray.service kalnor-tray-login.service"' \
    '  echo "Caches/Desktop profile: ~/.cache/kalnor ~/.config/Kalnor | Optional data/config: ~/.local/state/kalnor ~/.config/kalnor"' \
    'fi' \
    > $pkg/DEBIAN/postrm; or exit 1
chmod 0755 $pkg/DEBIAN/postrm; or exit 1
pushd $pkg; or exit 1
find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums
for ausgang in $pipestatus
    test $ausgang -eq 0; or exit 1
end
set -l groesse (du -sk usr | cut -f1); or exit 1
echo "Installed-Size: $groesse" >> DEBIAN/control; or exit 1
popd; or exit 1
set -l tmp (mktemp -d /dist/.paket.XXXXXXXX); or exit 1
set -l name kalnor_"$paketversion"_amd64.deb
dpkg-deb --build --root-owner-group -Zxz -z2 $pkg $tmp/$name; or exit 1
mv $tmp/$name /dist/$name; and rmdir $tmp; or exit 1
echo "/dist/$name"
