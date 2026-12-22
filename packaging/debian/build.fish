#!/usr/bin/env fish
# Native amd64 release in Debian 13. Only the allowlisted source archive enters the build.
set -l rezept (path resolve (status dirname))
set -l repo (path resolve $rezept/../..)
set -l ziel $repo/target/debian
mkdir -p $ziel/cache; or exit 1
set -l quellen (mktemp -d $ziel/quellen.XXXXXXXX); or exit 1
python3 $repo/packaging/arch/quellen.py $repo $quellen; or exit 1
set -l archiv $quellen/*.tar
set -l modell (path resolve $quellen/ggml-base-q5_1.bin); or exit 1
docker build --platform linux/amd64 --target builder -t kalnor-debian-build:trixie $rezept; or exit 1
docker run --rm --platform linux/amd64 --user (id -u):(id -g) -e SOURCE_DATE_EPOCH \
    -v "$archiv:/quellen.tar:ro" -v "$modell:/modell.bin:ro" -v "$rezept:/rezept:ro" -v "$ziel/cache:/cache" -v "$ziel:/dist" \
    kalnor-debian-build:trixie
