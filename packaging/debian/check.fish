#!/usr/bin/env fish
# Exercises two actual .deb artifacts in a disposable Debian installation.
if test (count $argv) -ne 2
    echo "Aufruf: fish packaging/debian/check.fish <voriges.deb> <neues.deb>" >&2
    exit 2
end
set -l rezept (path resolve (status dirname))
set -l alt (path resolve $argv[1])
set -l neu (path resolve $argv[2])
test -f $alt; and test -f $neu; or exit 1
docker build --platform linux/amd64 --target acceptance -t kalnor-debian-check:trixie $rezept; or exit 1
# Chromium uses its own user-namespace sandbox; Docker's default seccomp profile blocks unshare.
docker run --rm --platform linux/amd64 --security-opt seccomp=unconfined \
    -v "$rezept:/rezept:ro" -v "$alt:/tmp/alt.deb:ro" -v "$neu:/tmp/neu.deb:ro" \
    kalnor-debian-check:trixie
