#!/usr/bin/env bash
# Collect the source packages for everything an AppImage bundles, at the
# exact versions its own manifest lists, into one tar beside it. Ubuntu's
# FFmpeg build is GPL. Run by hand: releases do not attach the tar, and
# link to Launchpad from inside the AppImage instead (D137). Runs INSIDE
# ubuntu:24.04 as root, soon after build-appimage.sh: the archive drops
# superseded versions, and a missing one fails the run.
#
#   podman run --rm -v "$PWD:/srv:z" -w /srv ubuntu:24.04 \
#     bash packaging/build-appimage-sources.sh <version>
set -euo pipefail

VERSION="${1:?usage: build-appimage-sources.sh <version>}"
OUT=$PWD/packaging/appimage/out
APPIMAGE=$OUT/satori-$VERSION-linux-x86_64.AppImage
NAME=satori-$VERSION-appimage-sources

export DEBIAN_FRONTEND=noninteractive
sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/ubuntu.sources
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates dpkg-dev >/dev/null

# On disk beside the output, not in /tmp: this is hundreds of megabytes.
WORK=$(mktemp -d -p "$OUT")
trap 'rm -rf "$WORK"' EXIT
chmod 0755 "$WORK"
mkdir "$WORK/x" "$WORK/$NAME"
(cd "$WORK/x" && "$APPIMAGE" --appimage-extract 'usr/share/doc/satori/*' >/dev/null)
MANIFEST=$WORK/x/squashfs-root/usr/share/doc/satori/BUNDLED-PACKAGES.txt
cp "$MANIFEST" "$WORK/$NAME/"

# The rows follow the "package source version" heading.
awk 'on && NF == 3 { print $2 "=" $3 } /^package source version$/ { on = 1 }' \
    "$MANIFEST" | sort -u > "$WORK/wanted"
[[ -s $WORK/wanted ]] || { echo "no packages in the manifest" >&2; exit 1; }
cd "$WORK/$NAME"
xargs apt-get source -qq --download-only --only-source < "$WORK/wanted"

# One .dsc per source, or something was skipped.
want=$(wc -l < "$WORK/wanted")
got=$(find . -name '*.dsc' | wc -l)
[[ $want == "$got" ]] || { echo "wanted $want sources, got $got" >&2; exit 1; }

# Uncompressed: the contents already are.
tar -C "$WORK" -cf "$OUT/$NAME.tar" "$NAME"
echo "$got source packages"
ls -l "$OUT"
