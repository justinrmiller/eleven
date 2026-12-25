#!/usr/bin/env bash
# Build the Windows release package into dist/ (run it in Git Bash, with MSVC installed):
#   eleven-<version>-windows-x86_64.zip    (eleven.exe, README)
set -euo pipefail

cd "$(dirname "$0")/.."

case "$(uname -s)" in
  MINGW* | MSYS*) ;;
  *)
    echo "package-windows.sh must be run on Windows, in Git Bash" >&2
    exit 1
    ;;
esac

version="$(./scripts/version.sh)"
target="x86_64-pc-windows-msvc"
# Link the C runtime in, so that nobody has to install the Visual C++ Redistributable. With
# --target, the flags don't apply to build scripts and proc macros.
RUSTFLAGS="-C target-feature=+crt-static" cargo build -p eleven --profile dist --locked --target "$target"

exe="target/$target/dist/eleven.exe"
if grep -qai 'vcruntime140' "$exe"; then
  echo "$exe needs the Visual C++ Redistributable" >&2
  exit 1
fi

name="eleven-${version}-windows-x86_64"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p dist "$tmp/$name"
cp "$exe" README.md "$tmp/$name/"

# Git Bash has no zip, and PowerShell's Compress-Archive writes backslashes in the names, which
# not every unzip tool takes for folders. Windows' own tar can write zip files.
rm -f "dist/$name.zip"
"$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -a -c -f "$(cygpath -w "$PWD/dist/$name.zip")" \
  -C "$(cygpath -w "$tmp")" "$name"
echo "Built dist/${name}.zip"
