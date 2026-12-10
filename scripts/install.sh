#!/bin/bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ALFRED_WORKFLOWS_DIR="$HOME/Library/Application Support/Alfred/Alfred.alfredpreferences/workflows"
WF_DEST="$ALFRED_WORKFLOWS_DIR/user.workflow.alfred-server-monitor"
BIN_DEST="$HOME/.local/bin"

echo "==> Building srvmon (release)..."
cd "$REPO_DIR"
cargo build --release

echo "==> Installing srvmon CLI to $BIN_DEST/srvmon..."
mkdir -p "$BIN_DEST"
cp -f "$REPO_DIR/target/release/srvmon" "$BIN_DEST/srvmon"
chmod 755 "$BIN_DEST/srvmon"

echo "==> Installing Alfred Server Monitor workflow to $WF_DEST..."
mkdir -p "$WF_DEST/ServerMonitor.alfredui"
cp -f "$REPO_DIR/workflow/info.plist" "$WF_DEST/info.plist"
if [[ -f "$REPO_DIR/workflow/icon.png" ]]; then
  cp -f "$REPO_DIR/workflow/icon.png" "$WF_DEST/icon.png"
  cp -f "$REPO_DIR/workflow/icon.png" "$WF_DEST/A1B2C3D4-1111-4000-8000-000000000001.png"
  cp -f "$REPO_DIR/workflow/icon.png" "$WF_DEST/A1B2C3D4-1111-4000-8000-000000000031.png"
fi
if [[ -f "$REPO_DIR/workflow/icon-ssh.png" ]]; then
  cp -f "$REPO_DIR/workflow/icon-ssh.png" "$WF_DEST/A1B2C3D4-1111-4000-8000-000000000011.png"
fi
cp -f "$REPO_DIR/workflow/ServerMonitor.alfredui/ui.json" "$WF_DEST/ServerMonitor.alfredui/ui.json"
cp -f "$REPO_DIR/workflow/ServerMonitor.alfredui/srvmon-run.sh" "$WF_DEST/ServerMonitor.alfredui/srvmon-run.sh"
cp -f "$REPO_DIR/target/release/srvmon" "$WF_DEST/ServerMonitor.alfredui/srvmon"
chmod 755 "$WF_DEST/ServerMonitor.alfredui/srvmon-run.sh" "$WF_DEST/ServerMonitor.alfredui/srvmon"

echo "==> Stopping running srvmon daemon (if any) so new binary takes effect..."
"$BIN_DEST/srvmon" stop >/dev/null 2>&1 || true

echo "==> Done! Open Alfred 6 and type 'gpu' (⌘1), 'sys' (⌘2), or 'ssh' (⌘3)."
