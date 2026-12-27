#!/usr/bin/env fish
# Build the current checkout as a local package. Arguments go to makepkg
# (e.g. -si to resolve dependencies and install with pacman).
set -l rezept (path resolve (status dirname))
set -l repo (path resolve $rezept/../..)
set -l pakete $repo/target/arch
mkdir -p $pakete
or exit 1
set -l bau (mktemp -d $pakete/build.XXXXXXXX)
or exit 1
python3 $rezept/quellen.py $repo $bau
or exit 1

set -q PKGDEST; or set -gx PKGDEST $pakete
set -q CARGO_TARGET_DIR; or set -gx CARGO_TARGET_DIR $pakete/cargo
cd $bau
or exit 1
exec makepkg $argv
