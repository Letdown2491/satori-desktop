#!/usr/bin/env bash
# Build the x86_64 AppImage from an already-built release binary. Runs
# INSIDE an ubuntu:24.04 container as root, never on the host: the
# bundled libraries must come from the distro the binary was built on.
#
#   podman run --rm -v "$PWD:/srv:z" -w /srv ubuntu:24.04 \
#     bash packaging/build-appimage.sh <version> [binary]
#
# The binary defaults to target/release/satori-desktop. The result lands
# in packaging/appimage/out/.
#
# - Linked libraries AND the GStreamer plugins are bundled. The plugins
#   are dlopen'd, so ldd on the binary never lists them; nor does it list
#   libsoup, which the soup plugin dlopens in turn.
# - Everything finds its neighbors through a relative RUNPATH.
#   LD_LIBRARY_PATH would leak into the browser we launch.
# - glibc, libstdc++, and whatever the host's graphics drivers share with
#   us stay the host's (HOST_LIBS). The floor is the binary's: glibc 2.39.
# - GStreamer needs no TLS here: every pipeline reads the plain-HTTP
#   localhost proxy (core's video_proxy.rs) or a local file.
set -euo pipefail

VERSION="${1:?usage: build-appimage.sh <version> [binary]}"
BINARY="${2:-target/release/satori-desktop}"
ID=io.github.Letdown2491.satori
ARCH=$(uname -m)
[[ $ARCH == x86_64 ]] || { echo "only x86_64 is supported, not $ARCH" >&2; exit 1; }
[[ -f $BINARY ]] || { echo "missing $BINARY; build it first" >&2; exit 1; }

# Both pinned by tag and digest. The runtime is passed explicitly,
# because appimagetool otherwise downloads whatever is newest.
TOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
TOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates curl file \
    patchelf desktop-file-utils libxkbcommon-x11-0 libsoup-3.0-0 \
    libgstreamer1.0-0 gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
    gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-alsa \
    gstreamer1.0-pulseaudio gstreamer1.0-tools >/dev/null

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
APPDIR=$WORK/AppDir
LIB=$APPDIR/usr/lib
PLUGINS=$LIB/gstreamer-1.0
SYS=/usr/lib/$ARCH-linux-gnu
mkdir -p "$APPDIR/usr/bin" "$PLUGINS" "$LIB/gio-empty" "$APPDIR/usr/libexec"

install -m 0755 "$BINARY" "$APPDIR/usr/bin/satori-desktop"
install -m 0755 "$SYS/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" "$APPDIR/usr/libexec/"

# A missing plugin fails the build here, not as silent dead media later.
for p in \
    coreelements typefindfunctions playback app audioconvert audioresample \
    audiorate volume videoconvertscale videorate ogg vorbis opus theora \
    subparse pbtypes alsa \
    soup isomp4 matroska vpx autodetect pulseaudio audioparsers wavparse \
    flac mpg123 id3demux icydemux avi flv deinterlace videofilter \
    videoparsersbad mpegtsdemux aom \
    libav
do
    install -m 0644 "$SYS/gstreamer-1.0/libgst$p.so" "$PLUGINS/"
done

# Left to the host, after the AppImage project's excludelist. libcom_err
# is on that list but bundled here: a stock Debian 13 lacks it, and
# without it neither libsoup nor libav loads.
HOST_LIBS='^(ld-linux.*|lib(c|m|dl|rt|pthread|resolv|util|mvec|anl|stdc\+\+|gcc_s|GL|EGL|GLX|GLdispatch|OpenGL|GLESv2|drm|gbm|glapi|vulkan|xcb|xcb-dri2|xcb-dri3|X11|X11-xcb|wayland-client|asound|fontconfig|freetype|harfbuzz|fribidi|expat|z|uuid|ICE|SM))\.so(\..*)?$'

# SRC lists every system file we bundle, for the license manifest.
SRC=$WORK/sources.list
printf '%s\n' "$SYS/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" > "$SRC"
for f in "$PLUGINS"/*.so; do echo "$SYS/gstreamer-1.0/${f##*/}"; done >> "$SRC"

# ldd resolves the whole closure, so one pass is enough. Assign its
# output first: a failure inside a pipeline or <() would go unnoticed.
deps=$(for f in "$APPDIR/usr/bin/satori-desktop" "$APPDIR/usr/libexec/gst-plugin-scanner" \
    "$PLUGINS"/*.so "$SYS/libsoup-3.0.so.0"; do ldd "$f"; done)
if grep 'not found' <<<"$deps"; then
    echo "unresolved libraries" >&2
    exit 1
fi
{ awk '$2 == "=>" { print $3 }' <<<"$deps"; echo "$SYS/libsoup-3.0.so.0"; } |
    sort -u > "$WORK/deps"
while read -r so; do
    name=${so##*/}
    if [[ $name =~ $HOST_LIBS ]]; then continue; fi
    [[ -e $LIB/$name ]] && continue
    install -m 0644 "$(readlink -f "$so")" "$LIB/$name"
    echo "$so" >> "$SRC"
done < "$WORK/deps"

# RUNPATH is not transitive, so every file carries its own.
for f in "$LIB"/*.so*; do patchelf --set-rpath '$ORIGIN' "$f"; done
for f in "$PLUGINS"/*.so; do patchelf --set-rpath '$ORIGIN/..' "$f"; done
for f in "$APPDIR/usr/bin/satori-desktop" "$APPDIR/usr/libexec/gst-plugin-scanner"; do
    patchelf --set-rpath '$ORIGIN/../lib' "$f"
done

# Licenses: each bundled package's copyright file, plus the exact source
# package and version (Ubuntu's FFmpeg build is GPL).
DOC=$APPDIR/usr/share/doc
mkdir -p "$DOC/satori"
install -m 0644 LICENSE "$DOC/satori/LICENSE"
while read -r f; do
    # usrmerge: dpkg may know the file by its /lib or its /usr/lib path.
    real=$(readlink -f "$f")
    owner=$(dpkg -S "$real" 2>/dev/null || dpkg -S "${real#/usr}" 2>/dev/null) ||
        { echo "no package owns $f" >&2; exit 1; }
    echo "${owner%%:*}"
done < "$SRC" | sort -u > "$WORK/packages"
{
    echo "This AppImage bundles unmodified code from these Ubuntu 24.04 packages;"
    echo "only the library search path (RUNPATH) was changed. Each package's"
    echo "license is in the directory of the same name. Sources:"
    echo "https://launchpad.net/ubuntu/+source/<source>/<version>"
    echo
    echo "package source version"
    while read -r p; do
        dpkg-query -W -f='${Package} ${source:Package} ${source:Version}\n' "$p" | sort -u
        mkdir -p "$DOC/$p"
        cp -L "/usr/share/doc/$p/copyright" "$DOC/$p/copyright"
    done < "$WORK/packages"
} > "$DOC/satori/BUNDLED-PACKAGES.txt"
# The copyright files point at these instead of repeating their text.
cp -rL /usr/share/common-licenses "$DOC/common-licenses"

install -Dm 0644 "packaging/$ID.desktop" "$APPDIR/usr/share/applications/$ID.desktop"
install -Dm 0644 "packaging/$ID.metainfo.xml" "$APPDIR/usr/share/metainfo/$ID.metainfo.xml"
install -Dm 0644 "packaging/icons/512x512/apps/$ID.png" \
    "$APPDIR/usr/share/icons/hicolor/512x512/apps/$ID.png"
ln -s "usr/share/applications/$ID.desktop" "$APPDIR/$ID.desktop"
ln -s "usr/share/icons/hicolor/512x512/apps/$ID.png" "$APPDIR/$ID.png"
ln -s "$ID.png" "$APPDIR/.DirIcon"

# GST_*: only the bundled plugins, with a registry of their own (the
# system's lists plugins built for another GStreamer). GIO_MODULE_DIR:
# the host's GIO modules are built for the host's glib, not ours.
cat > "$APPDIR/AppRun" <<'RUN'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
export SATORI_HOST_PATH="$PATH"
export PATH="$HERE/usr/libexec/host-tools:$PATH"
export GST_PLUGIN_SYSTEM_PATH_1_0="$HERE/usr/lib/gstreamer-1.0"
export GST_PLUGIN_PATH_1_0=
export GST_PLUGIN_SCANNER_1_0="$HERE/usr/libexec/gst-plugin-scanner"
export GST_REGISTRY_1_0="${XDG_CACHE_HOME:-$HOME/.cache}/satori-appimage/gstreamer-registry.bin"
export GIO_MODULE_DIR="$HERE/usr/lib/gio-empty"
exec "$HERE/usr/bin/satori-desktop" "$@"
RUN

# gpui falls back to xdg-open when there is no portal. The browser must
# not inherit the settings above.
mkdir -p "$APPDIR/usr/libexec/host-tools"
cat > "$APPDIR/usr/libexec/host-tools/xdg-open" <<'OPEN'
#!/bin/sh
PATH="$SATORI_HOST_PATH"
export PATH
unset SATORI_HOST_PATH GST_PLUGIN_SYSTEM_PATH_1_0 GST_PLUGIN_PATH_1_0 \
    GST_PLUGIN_SCANNER_1_0 GST_REGISTRY_1_0 GIO_MODULE_DIR
exec xdg-open "$@"
OPEN
chmod 0755 "$APPDIR/AppRun" "$APPDIR/usr/libexec/host-tools/xdg-open"

curl -fsSL -o "$WORK/appimagetool" "$TOOL_URL"
curl -fsSL -o "$WORK/runtime" "$RUNTIME_URL"
printf '%s  %s\n' "$TOOL_SHA" "$WORK/appimagetool" "$RUNTIME_SHA" "$WORK/runtime" | sha256sum -c
chmod +x "$WORK/appimagetool"

OUT=packaging/appimage/out
mkdir -p "$OUT"
# No FUSE in the container, so the tool unpacks itself to run.
(cd "$WORK" && ARCH=$ARCH VERSION=$VERSION APPIMAGE_EXTRACT_AND_RUN=1 \
    ./appimagetool --no-appstream --runtime-file "$WORK/runtime" "$APPDIR" "$WORK/out.AppImage")
install -m 0755 "$WORK/out.AppImage" "$OUT/satori-$VERSION-linux-$ARCH.AppImage"
ls -l "$OUT"
