#!/usr/bin/env bash
#
# Pack the server without a UI (`localrouterd`) into the archive attached to a
# release: the program, the browser UI next to it, the service examples and the
# licenses, in one folder named like the archive.
#
# Usage:
#   scripts/package-server.sh --version 0.0.209 --target TRIPLE \
#     --binary-dir DIR --ui-dir DIR --out-dir DIR
#
# Options:
#   --version X.Y.Z   Version in the archive's name, without a leading "v"
#   --target TRIPLE   Rust target the program was built for
#   --binary-dir DIR  Where cargo put it, e.g. target/<triple>/release
#   --ui-dir DIR      The built frontend (`npm run build` writes dist/)
#   --out-dir DIR     Where to write the archive; created when missing
#
# Prints the path of the archive.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() {
  echo "error: $*" >&2
  exit 1
}

VERSION=""
TARGET=""
BINARY_DIR=""
UI_DIR=""
OUT_DIR=""

while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || die "$1 needs a value"
  case "$1" in
    --version)    VERSION="$2" ;;
    --target)     TARGET="$2" ;;
    --binary-dir) BINARY_DIR="$2" ;;
    --ui-dir)     UI_DIR="$2" ;;
    --out-dir)    OUT_DIR="$2" ;;
    *)            die "unknown argument: $1" ;;
  esac
  shift 2
done

[ -n "$BINARY_DIR" ] || die "--binary-dir is required"
[ -n "$UI_DIR" ] || die "--ui-dir is required"
[ -n "$OUT_DIR" ] || die "--out-dir is required"
echo "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.]+)?$' \
  || die "--version must be semver without a leading 'v' (got '$VERSION')"

case "$TARGET" in
  x86_64-*)  arch=x64 ;;
  aarch64-*) arch=arm64 ;;
  *)         die "unsupported target '$TARGET'" ;;
esac
program=localrouterd
case "$TARGET" in
  *-apple-darwin)       os=macos ;;
  *-unknown-linux-gnu)  os=linux ;;
  *-pc-windows-msvc)    os=windows; program=localrouterd.exe ;;
  *)                    die "unsupported target '$TARGET'" ;;
esac

[ -f "$BINARY_DIR/$program" ] || die "no $program in $BINARY_DIR"
# Without it the server would start and silently serve no browser UI.
[ -f "$UI_DIR/index.html" ] || die "no built frontend in $UI_DIR"

name="localrouterd-$VERSION-$os-$arch"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/$name/ui"
cp "$BINARY_DIR/$program" "$stage/$name/$program"
chmod 755 "$stage/$name/$program"
cp -R "$UI_DIR/." "$stage/$name/ui/"
cp -R "$ROOT_DIR/packaging/service" "$stage/$name/service"
cp "$ROOT_DIR/LICENSE" "$ROOT_DIR/THIRD-PARTY-LICENSES.md" "$stage/$name/"

if [ "$os" = windows ]; then
  archive="$OUT_DIR/$name.zip"
  rm -f "$archive"
  # Git Bash on the Windows runners has no zip, but they have 7-Zip.
  if command -v zip >/dev/null 2>&1; then
    (cd "$stage" && zip -qr "$archive" "$name")
  else
    (cd "$stage" && 7z a -tzip -bso0 "$(cygpath -w "$archive")" "$name")
  fi
else
  archive="$OUT_DIR/$name.tar.gz"
  # Files belong to root rather than to the build machine's user, and macOS
  # adds no "._" files. The two tars name these options differently.
  if tar --version | grep -q bsdtar; then
    owner=(--uid 0 --gid 0)
  else
    owner=(--owner=0 --group=0 --numeric-owner)
  fi
  COPYFILE_DISABLE=1 tar "${owner[@]}" -C "$stage" -czf "$archive" "$name"
fi

echo "$archive"
