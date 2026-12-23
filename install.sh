#!/bin/sh
set -eu

cd "$(dirname "$0")"
prefix="${COFFEE_PREFIX:-${KAHVE_PREFIX:-$HOME/.local}}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
apps="$data/applications"
icons="$data/icons/hicolor/512x512/apps"
launcher="$apps/coffee.desktop"
binary="$prefix/bin/coffee"

cargo build --release --locked
mkdir -p "$prefix/bin"
staged="$(mktemp "$prefix/bin/.coffee-install.XXXXXX")"
trap 'rm -f -- "$staged"' EXIT
install -m755 target/release/coffee "$staged"
mv -f -- "$staged" "$binary"
install -Dm644 assets/icon.png "$icons/coffee-media-player.png"
install -Dm644 LICENSE "$data/coffee/LICENSE"
install -Dm644 assets/LUCIDE-LICENSE "$data/coffee/LUCIDE-LICENSE"
for license in PHOTO-CODEC-NOTICES.txt Apache-2.0.txt JPEG-XR-LICENSE.txt TRACKER-LICENSE.txt; do
    install -Dm644 "packaging/$license" "$data/coffee/$license"
done
mkdir -p "$apps"
staged="$(mktemp "$apps/.coffee-launcher.XXXXXX.desktop")"
# Exec values have separate desktop-entry and quoted command-line escaping.
escaped="$(printf '%s' "$binary" | sed 's/\\/\\\\\\\\/g; s/["`$]/\\\\&/g; s/%/%%/g')"
while IFS= read -r line; do
    case "$line" in
        'Exec=coffee %U') printf 'Exec="%s" %%U\n' "$escaped" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < assets/coffee.desktop > "$staged"
if command -v desktop-file-validate >/dev/null 2>&1; then desktop-file-validate "$staged"; fi
chmod 0644 "$staged"
mv -f -- "$staged" "$launcher"
legacy="$apps/kahve-native.desktop"
if [ -f "$legacy" ] && grep -Fxq 'Name=Kahve Player' "$legacy" &&
    grep -Fxq "Exec=\"$prefix/bin/kahve-native\" %U" "$legacy"; then
    rm -f -- "$legacy"
fi
if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database "$apps"; fi
printf 'Installed %s and %s\n' "$binary" "$launcher"
