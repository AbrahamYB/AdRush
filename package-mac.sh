#!/usr/bin/env bash
# Builds AdRush.app with everything inside and packs it into a dmg, on an Apple silicon Mac.
# Usage: ./package-mac.sh [dmg]   (default: dist/AdRush.dmg)
# Needs Rust, cmake, ninja, and codex/codex and codex/codex-code-mode-host; browser-engine/ublock is optional.
# The app is only signed ad hoc, not by Apple, so macOS blocks a downloaded copy until it is allowed (see README).
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
dmg="${1:-$src/dist/AdRush.dmg}"
export CEF_PATH="${CEF_PATH:-$HOME/.local/share/tauri-cef}"

for need in codex/codex codex/codex-code-mode-host; do
  [ -x "$src/$need" ] || { echo "Missing $need (from the OpenAI Codex releases)." >&2; exit 1; }
done
(cd "$src/src-tauri" && cargo build --release)
(cd "$src/browser-engine" && cargo build --release)

framework="$(find "$CEF_PATH" -type d -name 'Chromium Embedded Framework.framework' -path '*aarch64*' | sort -V | tail -1)"
[ -n "$framework" ] || { echo "CEF was not found under $CEF_PATH." >&2; exit 1; }

# one app folder: the program, its name and identifier, and "1" for one that stays out of the Dock
bundle() {
  local app="$1" program="$2" name="$3" id="$4" hidden="$5"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  cp "$program" "$app/Contents/MacOS/$name"
  cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>$name</string>
<key>CFBundleExecutable</key><string>$name</string>
<key>CFBundleIdentifier</key><string>$id</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>1.0.0</string>
<key>CFBundleVersion</key><string>1.0.0</string>
<key>CFBundleIconFile</key><string>AdRush</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>LSUIElement</key><$([ "$hidden" = 1 ] && echo true || echo false)/>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
}

app="$src/dist/AdRush.app"
rm -rf "$app"
bundle "$app" "$src/src-tauri/target/release/adrush" AdRush local.adrush 0
resources="$app/Contents/Resources"
mkdir -p "$resources/codex"
install -m755 "$src/codex/codex" "$src/codex/codex-code-mode-host" "$resources/codex/"
cp "$src/README.md" "$resources/"

# Chromium needs its framework and five helper apps inside the browser's app
browser="$resources/browser-engine/AdRush Browser.app"
program="$src/browser-engine/target/release/adrush-browser"
bundle "$browser" "$program" "AdRush Browser" local.adrush-browser 1
mkdir -p "$browser/Contents/Frameworks"
cp -R "$framework" "$browser/Contents/Frameworks/"
for kind in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  helper="AdRush Browser Helper$kind"
  id="local.adrush-browser.helper$(echo "$kind" | tr -d ' ()' | tr '[:upper:]' '[:lower:]')"
  bundle "$browser/Contents/Frameworks/$helper.app" "$program" "$helper" "$id" 1
done
if [ -f "$src/browser-engine/ublock/manifest.json" ]; then
  cp -R "$src/browser-engine/ublock" "$browser/Contents/Resources/"
  rm -rf "$browser/Contents/Resources/ublock/_metadata"
fi

icons="$(mktemp -d)/AdRush.iconset"
mkdir -p "$icons"
for size in 16 32 128 256 512; do
  sips -z $size $size "$src/src-tauri/icons/icon.png" --out "$icons/icon_${size}x$size.png" >/dev/null
  sips -z $((size * 2)) $((size * 2)) "$src/src-tauri/icons/icon.png" --out "$icons/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/AdRush.icns"

# inside out: Apple silicon runs nothing unsigned
codesign --force --deep --sign - "$browser"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -volname AdRush -srcfolder "$stage" -ov -format UDZO "$dmg"
echo "AdRush is in $dmg ($(du -sh "$dmg" | cut -f1))."
