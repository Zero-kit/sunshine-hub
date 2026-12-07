#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
directory="$HOME/Library/Application Support/Sunshine Hub"
edge_directory="$HOME/Library/Application Support/Microsoft Edge/NativeMessagingHosts"
host_name="io.github.zero_kit.sunshine_hub_mouse"
app="$directory/SunshineHubMouse"
mkdir -p "$directory" "$edge_directory"

temp=$(mktemp -d)
trap 'rm -rf -- "$temp"' EXIT
MACOSX_DEPLOYMENT_TARGET=12.0 swiftc -O "$root/MouseHost.swift" -o "$temp/SunshineHubMouse"
codesign --force --sign - --identifier "$host_name" "$temp/SunshineHubMouse"
install -m 755 "$temp/SunshineHubMouse" "$app"

python3 - "$root/extension/manifest.json" "$app" "$edge_directory/$host_name.json" "$host_name" <<'PY'
import base64
import hashlib
import json
from pathlib import Path
import sys

extension, app, manifest, name = sys.argv[1:]
key = base64.b64decode(json.loads(Path(extension).read_text())["key"])
extension_id = hashlib.sha256(key).hexdigest()[:32].translate(str.maketrans("0123456789abcdef", "abcdefghijklmnop"))
Path(manifest).write_text(json.dumps({
    "name": name,
    "description": "Sunshine Hub macOS mouse capture",
    "path": app,
    "type": "stdio",
    "allowed_origins": [f"chrome-extension://{extension_id}/"],
}, indent=2) + "\n")
PY

printf '%s\n' "原生鼠标组件已安装。请在 edge://extensions 加载以下目录：" "$root/extension"
