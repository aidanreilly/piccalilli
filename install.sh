#!/bin/sh
# Installs Piccalilli for the current user. Run with --remove to uninstall.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin/piccalilli"
app="$HOME/.local/share/applications/piccalilli.desktop"
icon="$HOME/.local/share/icons/hicolor/scalable/apps/piccalilli.svg"
if [ "${1:-}" = "--remove" ]; then
    rm -f "$bin" "$app" "$icon"
    echo "Removed. Your preset library is untouched."
    exit
fi
[ -x "$here/piccalilli" ] || { echo "Build it first: cargo build --release && cp target/release/piccalilli ." >&2; exit 1; }
install -Dm755 "$here/piccalilli" "$bin"
install -Dm644 "$here/packaging/piccalilli.svg" "$icon"
# A running desktop only looks for new icons when this folder's timestamp changes.
touch "$HOME/.local/share/icons/hicolor"
install -d "$(dirname "$app")"
sed "s|^Exec=.*|Exec=\"$bin\"|" "$here/packaging/piccalilli.desktop" > "$app"
echo "Installed to $bin"
