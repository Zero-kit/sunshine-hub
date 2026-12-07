"""Verify the macOS helper protocol without enabling mouse capture."""

import base64
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys


def frame(message):
    body = json.dumps(message).encode()
    return struct.pack("<I", len(body)) + body


def read_frames(data):
    while data:
        length, = struct.unpack_from("<I", data)
        yield json.loads(data[4:4 + length])
        data = data[4 + length:]


root = Path(__file__).resolve().parents[1]
manifest = json.loads((root / "native-mouse/extension/manifest.json").read_text())
key = base64.b64decode(manifest["key"])
extension = hashlib.sha256(key).hexdigest()[:32].translate(str.maketrans("0123456789abcdef", "abcdefghijklmnop"))
binary = sys.argv[1]
wrong = subprocess.run([binary, "chrome-extension://" + "a" * 32 + "/"],
                       input=b"", capture_output=True, timeout=5)
assert wrong.returncode != 0 and not wrong.stdout
result = subprocess.run(
    [binary, f"chrome-extension://{extension}/"],
    input=frame({"type": "release"}) + frame({"type": "ping"}) + frame({"type": "release"}),
    capture_output=True, timeout=5, check=True,
)
assert list(read_frames(result.stdout)) == [{"type": "state", "captured": False}] * 2
print("Native messaging identity, framing and release passed.")
