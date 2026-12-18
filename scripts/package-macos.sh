#!/usr/bin/env bash
# Build macOS release packages into dist/: a universal (Apple Silicon + Intel) eleven.app as
#   eleven-<version>-macos-universal.dmg   (drag-to-Applications disk image)
#   eleven-<version>-macos-universal.zip
#   --skip-bundle   package the existing dist/eleven.app instead of building it (the release
#                   workflow's notarize job uses this after signing and stapling the app)
set -euo pipefail

cd "$(dirname "$0")/.."

version="$(./scripts/version.sh)"
if [[ "${1:-}" == "--skip-bundle" ]]; then
  [[ -d dist/eleven.app ]] || { echo "dist/eleven.app not found" >&2; exit 1; }
else
  ./scripts/bundle-macos.sh --universal
fi

base="dist/eleven-${version}-macos-universal"
rm -f "${base}.zip" "${base}.dmg"

ditto -c -k --keepParent dist/eleven.app "${base}.zip"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
staging="$tmp/eleven"
mkdir -p "$staging"
cp -R dist/eleven.app "$staging/"
ln -s /Applications "$staging/Applications"
hdiutil create -volname "eleven ${version}" -srcfolder "$staging" -ov -format UDZO "${base}.dmg" >/dev/null

lipo -info dist/eleven.app/Contents/MacOS/eleven
echo "Built ${base}.dmg and ${base}.zip"
