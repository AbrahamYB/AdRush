#!/usr/bin/env bash
# Builds AdRush and puts everything it needs into one app folder, with an entry in the app menu.
# Usage: ./package-linux.sh [folder]   (default: ~/Applications/AdRush)
#        ./package-linux.sh --appimage [file]   (default: ~/Applications/AdRush.AppImage)
# An AppImage is one file; it keeps pictures in ~/.local/share/image-grid/out. It needs appimagetool and the AppImage
# runtime (APPIMAGETOOL and APPIMAGE_RUNTIME, default ~/.local/share/appimage/), and uses the system's webkit2gtk-4.1.
# Run it again to update; pictures in the folder's out/ are left alone.
# Needs codex/codex and codex/codex-code-mode-host; browser-engine/ublock is optional.
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
image=""
if [ "${1:-}" = --appimage ]; then
  image="${2:-$HOME/Applications/AdRush.AppImage}"
  tool="${APPIMAGETOOL:-$HOME/.local/share/appimage/appimagetool-x86_64.AppImage}"
  runtime="${APPIMAGE_RUNTIME:-$HOME/.local/share/appimage/runtime-x86_64}"
  [ -x "$tool" ] && [ -f "$runtime" ] || { echo "Missing appimagetool ($tool) or the runtime ($runtime)." >&2; exit 1; }
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  app="$work/AdRush.AppDir"
else
  app="${1:-$HOME/Applications/AdRush}"
fi
export CEF_PATH="${CEF_PATH:-$HOME/.local/share/tauri-cef}"

for need in codex/codex codex/codex-code-mode-host; do
  [ -x "$src/$need" ] || { echo "Missing $need (from the OpenAI Codex releases)." >&2; exit 1; }
done
(cd "$src/src-tauri" && cargo build --release)
(cd "$src/browser-engine" && cargo build --release)

cef="$(dirname "$(find "$CEF_PATH" -name libcef.so -path '*linux*' | sort -V | tail -1)")"
[ -f "$cef/libcef.so" ] || { echo "CEF was not found under $CEF_PATH." >&2; exit 1; }

# the Chromium files go beside the browser program: in the app, and in the source build for the tests
chromium() {
  local to="$1" file
  for file in libcef.so libEGL.so libGLESv2.so libvk_swiftshader.so libvulkan.so.1 vk_swiftshader_icd.json \
      chrome_100_percent.pak chrome_200_percent.pak resources.pak icudtl.dat v8_context_snapshot.bin CREDITS.html; do
    if [ -f "$cef/$file" ]; then cp -f "$cef/$file" "$to/"; fi
  done
  rm -rf "$to/locales" && cp -r "$cef/locales" "$to/"
  strip "$to/libcef.so" # the download carries over a gigabyte of debugging names
}
chromium "$src/browser-engine/target/release"

mkdir -p "$app/codex" "$app/browser-engine"
install -m755 "$src/src-tauri/target/release/image-grid" "$app/AdRush"
install -m755 "$src/codex/codex" "$src/codex/codex-code-mode-host" "$app/codex/"
install -m755 "$src/browser-engine/target/release/image-grid-browser" "$app/browser-engine/"
chromium "$app/browser-engine"
rm -rf "$app/browser-engine/ublock"
if [ -f "$src/browser-engine/ublock/manifest.json" ]; then
  cp -r "$src/browser-engine/ublock" "$app/browser-engine/"
  rm -rf "$app/browser-engine/ublock/_metadata"
fi
cp "$src/src-tauri/icons/icon.png" "$app/icon.png"
cp "$src/README.md" "$app/"

menu="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$menu"
if [ -n "$image" ]; then
  cp "$app/icon.png" "$app/adrush.png"
  ln -s AdRush "$app/AppRun"
  printf '[Desktop Entry]\nType=Application\nName=AdRush\nExec=AdRush\nIcon=adrush\nCategories=Graphics;\n' > "$app/adrush.desktop"
  mkdir -p "$(dirname "$image")"
  # built beside the old one and moved over it, so a running AdRush is not cut off
  ARCH=x86_64 "$tool" --appimage-extract-and-run --no-appstream --runtime-file "$runtime" "$app" "$image.new"
  mv -f "$image.new" "$image"
  cp "$src/src-tauri/icons/icon.png" "$(dirname "$menu")/adrush.png"
  app_run="$image" icon="$(dirname "$menu")/adrush.png"
else
  app_run="$app/AdRush" icon="$app/icon.png"
fi
cat > "$menu/adrush.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=AdRush
Comment=Promotional images
Exec="$app_run"
Icon=$icon
Terminal=false
Categories=Graphics;
ENTRY
made="${image:-$app}"
echo "AdRush is in $made ($(du -sh "$made" | cut -f1)) and in your app menu."
