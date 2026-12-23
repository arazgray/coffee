#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
binary="${1:-target/debug/coffee}"
probe_dir="$(mktemp -d)"
trap 'rm -f -- "$probe_dir/probe.so"; rmdir -- "$probe_dir"' EXIT
cc -shared -fPIC tests/playback-history-probe.c -o "$probe_dir/probe.so" \
    -Wl,--no-as-needed -l:libmpv.so.2 -ldl
env -u WAYLAND_DISPLAY xvfb-run -a -s '-screen 0 1280x800x24 +extension GLX' \
    python3 tests/playback-history.py "$binary" "$probe_dir/probe.so"
env -u WAYLAND_DISPLAY xvfb-run -a -s '-screen 0 1280x900x24 +extension GLX' \
    python3 tests/hdr-tone-mapping.py "$binary" "$probe_dir/probe.so"
