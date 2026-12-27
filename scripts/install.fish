#!/usr/bin/env fish
# On Arch/CachyOS, makepkg builds the full package and installs it via pacman.
# Run from anywhere: fish <repo>/scripts/install.fish
set -l repo (path resolve (status dirname)/..)
if type -q pacman
    fish "$repo/packaging/arch/build.fish" -si $argv
    or exit $status
    # An older user-local binary earlier in PATH (e.g. ~/.local/bin/kalnor) shadows /usr/bin/kalnor.
    set -l aktiv (command -v kalnor)
    if test -n "$aktiv"; and test "$aktiv" != /usr/bin/kalnor
        echo "Warning: $aktiv shadows the newly installed /usr/bin/kalnor in PATH." >&2
        echo "  Running 'kalnor' would launch the older copy. Remove it with: rm $aktiv" >&2
    end
    if isatty stdin; and not contains -- --noconfirm $argv; and test -x /usr/bin/kalnor
        /usr/bin/kalnor setup
    end
    exit 0
end

set -l root $HOME/.local

cargo install --path $repo/crates/kalnor --bin kalnor --root $root --locked --force
or begin
    echo "Installation failed." >&2
    exit 1
end

$root/bin/kalnor --version
or begin
    echo "Version check failed." >&2
    exit 1
end

if contains -- $root/bin $PATH
    echo "~/.local/bin is in PATH."
else
    echo "Note: ~/.local/bin is NOT in PATH."
end

if isatty stdin
    $root/bin/kalnor setup
end
