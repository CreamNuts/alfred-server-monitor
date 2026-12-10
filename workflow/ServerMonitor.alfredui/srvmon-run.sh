#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

if [[ -x "$SCRIPT_DIR/srvmon" ]]; then
  exec "$SCRIPT_DIR/srvmon" "$@"
elif [[ -x "$HOME/.local/bin/srvmon" ]]; then
  exec "$HOME/.local/bin/srvmon" "$@"
elif [[ -x "/opt/homebrew/bin/srvmon" ]]; then
  exec "/opt/homebrew/bin/srvmon" "$@"
elif [[ -x "/usr/local/bin/srvmon" ]]; then
  exec "/usr/local/bin/srvmon" "$@"
elif command -v srvmon >/dev/null 2>&1; then
  exec "$(command -v srvmon)" "$@"
else
  printf '{"update":{"ids":{"statusLabel":{"text":"srvmon binary not found — reinstall Alfred Server Monitor"}}}}\n'
  exit 0
fi
