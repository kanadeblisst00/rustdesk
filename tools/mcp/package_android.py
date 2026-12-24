"""Prepare the MCP APK for upload without exposing signing keys to Gradle."""

import base64
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


def package(apk: Path, destination: Path):
    encoded = os.environ.get("MCP_ANDROID_KEYSTORE_BASE64", "")
    password = os.environ.get("MCP_ANDROID_STORE_PASSWORD", "")
    key_password = os.environ.get("MCP_ANDROID_KEY_PASSWORD", "")
    fingerprint = os.environ.get("MCP_ANDROID_CERT_SHA256", "").replace(":", "").strip().lower()
    if not any((encoded, password, key_password, fingerprint)):
        print("::warning::Android APK uses a temporary debug certificate. "
              "Updates may be rejected. Export server settings before uninstalling.")
        shutil.copyfile(apk, destination)
        return
    if not encoded or not password or not re.fullmatch("[0-9a-f]{64}", fingerprint):
        raise SystemExit("Incomplete Android signing configuration")

    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools"
    signers = [p for p in tools.glob("*/apksigner") if re.fullmatch(r"\d+\.\d+\.\d+", p.parent.name)]
    if not signers:
        raise SystemExit("Android SDK apksigner not found")
    signer = max(signers, key=lambda p: tuple(map(int, p.parent.name.split("."))))
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as private:
        keystore = Path(private) / "signing.jks"
        keystore.write_bytes(base64.b64decode("".join(encoded.split()), validate=True))
        signed = Path(private) / "signed.apk"
        env = {k: v for k, v in os.environ.items() if not k.startswith("MCP_ANDROID_")}
        result = subprocess.run(
            [signer, "sign", "--ks", keystore, "--ks-pass", "env:STORE_PASS",
             "--key-pass", "env:KEY_PASS", "--out", signed, apk],
            env=dict(env, STORE_PASS=password, KEY_PASS=key_password or password),
            stdin=subprocess.DEVNULL, capture_output=True,
        )
        if result.returncode:
            raise SystemExit("Android APK signing failed")
        verification = subprocess.run(
            [signer, "verify", "--print-certs", signed], env=env, capture_output=True, text=True,
        )
        digests = re.findall(r"^Signer #\d+ certificate SHA-256 digest: ([\da-fA-F]+)$",
                             verification.stdout, re.MULTILINE)
        if verification.returncode or [d.lower() for d in digests] != [fingerprint]:
            raise SystemExit("Android APK verification failed or signing certificate changed")
        shutil.copyfile(signed, destination)


if __name__ == "__main__":
    package(Path(sys.argv[1]), Path(sys.argv[2]))
