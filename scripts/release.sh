#!/usr/bin/env bash
# Build Entwine for release, and pack it to ship:
#
#   dist/entwine-<version>-<arch>.tar.gz          entwine-<version>-<arch>/entwine
#                                                 entwine-<version>-<arch>/dev.sabercoy.Entwine.svg
#   dist/entwine-<version>-<arch>.tar.gz.sha256
#
# Entwine uses the computer's own GTK 4 and libadwaita, so the binary runs
# on any distribution with glibc >= 2.39, GTK >= 4.12, libadwaita >= 1.5
# and libsoup 3 (Ubuntu 24.04, Linux Mint 22, Fedora 40 and newer). The
# glibc it needs depends on where it's built, so that's checked here: built
# on a newer distribution, it can quietly need a newer one (MAX_GLIBC
# changes the limit).
set -euo pipefail

cd "$(dirname "$0")/.."
max_glibc=${MAX_GLIBC:-2.39}
app=entwine
icon=data/dev.sabercoy.Entwine.svg

version=$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"name":"'$app'","version":"\([^"]*\)".*/\1/p')
[[ -n $version ]] || { echo "Couldn't read the version from Cargo.toml" >&2; exit 1; }
arch=$(uname -m)
name=$app-$version-$arch

if [[ -n $(git status --porcelain 2>/dev/null) ]]; then
    echo "Note: there are changes not committed; they're in this build." >&2
fi

cargo build --release --locked
binary=target/release/$app

# The newest glibc it needs.
needs=$(objdump -T "$binary" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
if [[ $(printf '%s\n%s\n' "$needs" "$max_glibc" | sort -V | tail -1) != "$max_glibc" ]]; then
    echo "The build needs glibc $needs, newer than $max_glibc: it wouldn't run on older distributions." >&2
    echo "Build it on one with glibc $max_glibc (e.g. in an ubuntu:24.04 container), or set MAX_GLIBC." >&2
    exit 1
fi

rm -rf "dist/$name" "dist/$name.tar.gz" "dist/$name.tar.gz.sha256"
mkdir -p "dist/$name"
install -m 755 "$binary" "dist/$name/$app"
install -m 644 "$icon" "dist/$name/"

# The same files give the same archive: ordered, owned by no one in
# particular, and dated by the last commit.
when=$(git log -1 --format=@%ct 2>/dev/null || date +@%s)
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="$when" \
    -C dist -czf "dist/$name.tar.gz" "$name"
rm -rf "dist/$name"
(cd dist && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")

size=$(du -h "dist/$name.tar.gz" | cut -f1)
echo "dist/$name.tar.gz ($size; needs glibc $needs or newer)"
