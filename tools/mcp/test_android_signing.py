import base64
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_android import package


class AndroidSigningTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.input = root / "debug.apk"
        self.input.write_bytes(b"debug")
        self.output = root / "release.apk"
        self.signer = root / "build-tools/35.0.0/apksigner"
        self.signer.parent.mkdir(parents=True)
        self.signer.touch()
        self.env = {
            "ANDROID_HOME": str(root),
            "RUNNER_TEMP": str(root),
            "MCP_ANDROID_KEYSTORE_BASE64": base64.b64encode(b"fixture").decode(),
            "MCP_ANDROID_STORE_PASSWORD": "test-pass",
            "MCP_ANDROID_CERT_SHA256": "AA:" * 31 + "AA",
        }

    def test_unconfigured_test_build_warns(self):
        with patch.dict(os.environ, {}, clear=True), patch("builtins.print") as warning:
            package(self.input, self.output)
        self.assertIn("::warning::", warning.call_args.args[0])
        self.assertEqual(self.output.read_bytes(), b"debug")

    def test_incomplete_configuration_stops(self):
        del self.env["MCP_ANDROID_CERT_SHA256"]
        with patch.dict(os.environ, self.env, clear=True), self.assertRaises(SystemExit):
            package(self.input, self.output)
        self.assertFalse(self.output.exists())

    def test_checks_the_final_apk_and_removes_private_files(self):
        for code, fingerprint in [(0, "b" * 64), (1, "a" * 64), (0, "a" * 64)]:
            def run(args, env, **kwargs):
                self.assertEqual(args[0], self.signer)
                self.assertNotIn("test-pass", str(args))
                self.assertNotIn("MCP_ANDROID_KEYSTORE_BASE64", env)
                if args[1] == "sign":
                    self.keystore = args[args.index("--ks") + 1]
                    self.assertEqual(self.keystore.read_bytes(), b"fixture")
                    self.assertEqual(env["KEY_PASS"], "test-pass")
                    args[args.index("--out") + 1].write_bytes(b"signed")
                    return subprocess.CompletedProcess(args, 0)
                self.assertNotIn("KEY_PASS", env)
                self.assertEqual(args[-1].read_bytes(), b"signed")
                return subprocess.CompletedProcess(
                    args, code, stdout=f"Signer #1 certificate SHA-256 digest: {fingerprint}\n"
                )

            with patch.dict(os.environ, self.env, clear=True), patch("subprocess.run", run):
                if code or fingerprint != "a" * 64:
                    with self.assertRaises(SystemExit):
                        package(self.input, self.output)
                    self.assertFalse(self.output.exists())
                else:
                    package(self.input, self.output)
                    self.assertEqual(self.output.read_bytes(), b"signed")
            self.assertFalse(self.keystore.exists())


if __name__ == "__main__":
    unittest.main()
