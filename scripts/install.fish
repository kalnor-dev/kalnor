#!/usr/bin/env fish
# Auf Arch baut makepkg das Gesamtpaket und installiert es mit pacman.
# Aufruf von überall: fish <repo>/scripts/install.fish
set -l repo (path resolve (status dirname)/..)
if type -q pacman
    fish "$repo/packaging/arch/build.fish" -si $argv
    or exit $status
    # Eine aeltere Kopie frueher im PATH (etwa ~/.local/bin/kalnor) verdeckt das Paket.
    set -l aktiv (command -v kalnor)
    if test -n "$aktiv"; and test "$aktiv" != /usr/bin/kalnor
        echo "Warnung: $aktiv verdeckt das eben installierte /usr/bin/kalnor im PATH." >&2
        echo "  Aufrufe von 'kalnor' starten sonst die alte Fassung. Entfernen mit: rm $aktiv" >&2
    end
    if isatty stdin; and not contains -- --noconfirm $argv; and test -x /usr/bin/kalnor
        /usr/bin/kalnor setup
    end
    exit 0
end

set -l root $HOME/.local

cargo install --path $repo/crates/kalnor --root $root --locked --force
or begin
    echo "Installation fehlgeschlagen." >&2
    exit 1
end

$root/bin/kalnor --version
or begin
    echo "Versionsprüfung fehlgeschlagen." >&2
    exit 1
end

if contains -- $root/bin $PATH
    echo "~/.local/bin ist im PATH."
else
    echo "Hinweis: ~/.local/bin ist NICHT im PATH."
end

if isatty stdin
    $root/bin/kalnor setup
end
