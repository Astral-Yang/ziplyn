#!/usr/bin/env bash
# Check both ICNS writers through Apple's reader before building the app.
set -euo pipefail
cd "$(dirname "$0")/../.."
command -v iconutil
venv="$(mktemp -d)"
trap 'rm -rf "$venv"' EXIT
python3 -m venv "$venv"
"$venv/bin/python" -m pip install --disable-pip-version-check 'Pillow>=10,<14'
"$venv/bin/python" -B packaging/test_file_icons.py
