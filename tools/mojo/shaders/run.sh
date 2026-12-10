#!/usr/bin/env bash
# Regenerate the app's transition shaders (crates/h3-transitions/transitions/*.glsl)
# from tools/mojo/shaders/generate.mojo.
#
# Mojo has no native Windows build — it runs inside WSL (Ubuntu 24.04, the
# repo mounted at /mnt/c). Mojo lives in a venv at ~/mojo-venv inside WSL:
#   wsl -d Ubuntu-24.04 -- bash -lc "python3 -m venv ~/mojo-venv && ~/mojo-venv/bin/pip install mojo"
#
# Usage (from anywhere):  bash tools/mojo/shaders/run.sh
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
WSL_REPO="$(wslpath -w "$REPO" 2>/dev/null | sed 's|\\|/|g; s|^C:|/mnt/c|' || echo "/mnt/c/Users/NVMax/Desktop/VideoBuilderH3")"

wsl -d Ubuntu-24.04 -- bash -lc "cd '$WSL_REPO' && ~/mojo-venv/bin/mojo run tools/mojo/shaders/generate.mojo"

echo
echo "Regenerated. Now run:  cargo test -p h3-transitions"