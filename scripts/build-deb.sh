#!/usr/bin/env bash
# Builds a Debian package from a release binary.
#
#   scripts/build-deb.sh                              # native (amd64 here), builds first
#   scripts/build-deb.sh aarch64-unknown-linux-gnu    # after scripts/cross-build-aarch64.sh
#
# Output: dist/rscope_<version>_<arch>.deb
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${1:-}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

if [[ -z "$TARGET" ]]; then
    cargo build --release --bins
    BIN_DIR=target/release
    ARCH=$(dpkg --print-architecture)
else
    BIN_DIR=target/$TARGET/release
    case "$TARGET" in
        x86_64-*) ARCH=amd64 ;;
        aarch64-*) ARCH=arm64 ;;
        armv7-*|arm-*) ARCH=armhf ;;
        *) echo "unknown target $TARGET" >&2; exit 1 ;;
    esac
fi
[[ -x $BIN_DIR/rscope ]] || { echo "missing $BIN_DIR/rscope: build it first" >&2; exit 1; }

# PipeWire is only a dependency if the binary was built with the pipewire feature.
DEPENDS="libc6 (>= 2.35), libgcc-s1, libasound2t64 | libasound2"
if readelf -d "$BIN_DIR/rscope" | grep -q libpipewire; then
    DEPENDS="$DEPENDS, libpipewire-0.3-0t64 | libpipewire-0.3-0 (>= 0.3.53)"
fi
if readelf -d "$BIN_DIR/rscope" | grep -q libjack; then
    DEPENDS="$DEPENDS, libjack-jackd2-0 | libjack0 | pipewire-jack"
fi

PKG=$(mktemp -d)
trap 'rm -rf "$PKG"' EXIT
ROOT=$PKG/rscope_${VERSION}_$ARCH
DOC=$ROOT/usr/share/doc/rscope

install -Dm755 "$BIN_DIR/rscope" "$ROOT/usr/bin/rscope"
[[ -x $BIN_DIR/rscope-bench ]] && install -Dm755 "$BIN_DIR/rscope-bench" "$ROOT/usr/bin/rscope-bench"
strip --strip-unneeded "$ROOT"/usr/bin/* 2>/dev/null || true   # cross binaries: host strip may refuse
install -Dm644 packaging/rscope.desktop "$ROOT/usr/share/applications/rscope.desktop"
install -Dm644 packaging/rscope.svg "$ROOT/usr/share/icons/hicolor/scalable/apps/rscope.svg"
install -Dm644 README.md "$DOC/README.md"
install -Dm644 packaging/config-pi-usb.toml "$DOC/examples/config-pi-usb.toml"
install -Dm644 packaging/rscope-kiosk.service "$DOC/examples/rscope-kiosk.service"
install -Dm755 packaging/xinitrc "$DOC/examples/xinitrc"
cat > "$DOC/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: rscope
Source: https://github.com/YuriDrak/rscope

Files: *
Copyright: $(date +%Y) YuriDrak
License: MIT or Apache-2.0
EOF

chmod 644 "$DOC/copyright"
SIZE=$(du -sk "$ROOT" | cut -f1)
mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<EOF
Package: rscope
Version: $VERSION
Section: sound
Priority: optional
Architecture: $ARCH
Maintainer: YuriDrak <noreply@users.noreply.github.com>
Installed-Size: $SIZE
Depends: $DEPENDS
Recommends: libegl1, libgles2 | libgl1, libwayland-client0, libxkbcommon0, libx11-6, libxcursor1, libxrandr2, libxi6
Suggests: cage, pipewire, pavucontrol | qpwgraph
Homepage: https://github.com/YuriDrak/rscope
Description: real-time multi-scope audio oscilloscope
 Full-screen audio oscilloscope with up to 8 scopes, Y-T, XY (Lissajous)
 and overlay modes, AC/DC coupling, Auto/Normal/Single trigger with
 holdoff, peak-preserving min/max downsampling, glow, persistence and
 fade-out. Captures from ALSA, PipeWire and PulseAudio devices (USB
 interfaces, monitor sources, loopbacks) with optional pass-through
 output, latency and xrun display. Renders with OpenGL ES 2.0, so it
 runs on a Raspberry Pi 3B as well as on desktops.
EOF

mkdir -p dist
OUT=dist/rscope_${VERSION}_$ARCH.deb
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "$OUT" >/dev/null
echo "built $OUT ($(du -h "$OUT" | cut -f1))"
