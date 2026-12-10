#!/bin/bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DIST_DIR="$REPO_DIR/dist"
STAGE_DIR="$DIST_DIR/stage"
OUT_NAME="${OUT_NAME:-Alfred-Server-Monitor.alfredworkflow}"
UNIVERSAL=false
BINARY_OVERRIDE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal)
      UNIVERSAL=true
      shift
      ;;
    --binary)
      BINARY_OVERRIDE="$2"
      shift 2
      ;;
    *)
      echo "Usage: $0 [--universal] [--binary /path/to/srvmon]" >&2
      exit 1
      ;;
  esac
done

cd "$REPO_DIR"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/ServerMonitor.alfredui"

BIN_SRC=""
if [[ -n "$BINARY_OVERRIDE" ]]; then
  BIN_SRC="$BINARY_OVERRIDE"
elif [[ "$UNIVERSAL" == "true" ]]; then
  echo "==> Building universal macOS binary (aarch64 + x86_64)..."
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  BIN_SRC="$DIST_DIR/srvmon-universal"
  lipo -create \
    "$REPO_DIR/target/aarch64-apple-darwin/release/srvmon" \
    "$REPO_DIR/target/x86_64-apple-darwin/release/srvmon" \
    -output "$BIN_SRC"
else
  echo "==> Building native release binary..."
  cargo build --release
  BIN_SRC="$REPO_DIR/target/release/srvmon"
fi

echo "==> Staging workflow bundle..."
cp -f "$REPO_DIR/workflow/info.plist" "$STAGE_DIR/info.plist"
cp -f "$REPO_DIR/workflow/icon.png" "$STAGE_DIR/icon.png"
cp -f "$REPO_DIR/workflow/icon.png" "$STAGE_DIR/A1B2C3D4-1111-4000-8000-000000000001.png"
cp -f "$REPO_DIR/workflow/icon.png" "$STAGE_DIR/A1B2C3D4-1111-4000-8000-000000000031.png"
cp -f "$REPO_DIR/workflow/icon-ssh.png" "$STAGE_DIR/A1B2C3D4-1111-4000-8000-000000000011.png"
cp -f "$REPO_DIR/workflow/ServerMonitor.alfredui/ui.json" "$STAGE_DIR/ServerMonitor.alfredui/ui.json"
cp -f "$REPO_DIR/workflow/ServerMonitor.alfredui/srvmon-run.sh" "$STAGE_DIR/ServerMonitor.alfredui/srvmon-run.sh"
cp -f "$BIN_SRC" "$STAGE_DIR/ServerMonitor.alfredui/srvmon"
chmod 755 "$STAGE_DIR/ServerMonitor.alfredui/srvmon-run.sh" "$STAGE_DIR/ServerMonitor.alfredui/srvmon"

rm -f "$DIST_DIR/$OUT_NAME"
(cd "$STAGE_DIR" && zip -q -r "$DIST_DIR/$OUT_NAME" .)
(cd "$DIST_DIR" && shasum -a 256 "$OUT_NAME" > "${OUT_NAME}.sha256")
rm -rf "$STAGE_DIR"

echo "==> Packaged: $DIST_DIR/$OUT_NAME"
cat "$DIST_DIR/${OUT_NAME}.sha256"
