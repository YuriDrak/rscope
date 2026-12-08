#!/usr/bin/env bash
# Builds rscope for 64-bit Raspberry Pi OS (aarch64) from an x86_64 machine.
#
#   scripts/cross-build-aarch64.sh                 # all features (PipeWire, PulseAudio, ALSA)
#   scripts/cross-build-aarch64.sh --features jack # extra cargo arguments are passed through
#
# Output: target/aarch64-unknown-linux-gnu/release/rscope (+ rscope-bench)
# Copy to the Pi:  scp target/aarch64-unknown-linux-gnu/release/rscope{,-bench} pi@raspberrypi:
set -euo pipefail
cd "$(dirname "$0")/.."

ENGINE=${ENGINE:-$(command -v docker || command -v podman || true)}
if [[ -z "$ENGINE" ]]; then
    echo "docker or podman is required (or see README: 'Cross-compiling without containers')" >&2
    exit 1
fi

"$ENGINE" build -t rscope-cross -f packaging/Dockerfile.cross-aarch64 packaging
"$ENGINE" run --rm \
    -u "$(id -u):$(id -g)" \
    -v "$PWD":/src -w /src \
    -e CARGO_HOME=/src/target/.cross-cargo-home \
    rscope-cross \
    cargo build --release --target aarch64-unknown-linux-gnu --bins "$@"

ls -l target/aarch64-unknown-linux-gnu/release/rscope target/aarch64-unknown-linux-gnu/release/rscope-bench
file target/aarch64-unknown-linux-gnu/release/rscope 2>/dev/null || true
