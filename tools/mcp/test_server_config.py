from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]


class ServerConfigTest(unittest.TestCase):
    def test_no_private_server_patch_or_manifest_exists(self):
        for rel in (
            ".github/patches/agent-mcp-server.diff",
            "tools/mcp/server-config.json",
            "tools/mcp/verify_server_config.py",
        ):
            self.assertFalse((ROOT / rel).exists(), f"Unexpected private server file: {rel}")

    def test_submodule_keeps_upstream_server_defaults(self):
        config_rs = (ROOT / "libs/hbb_common/src/config.rs").read_text(encoding="utf-8")
        self.assertIn(
            'pub const RENDEZVOUS_SERVERS: &[&str] = &["rs-ny.rustdesk.com"];',
            config_rs,
        )
        self.assertIn(
            'pub const RS_PUB_KEY: &str = "OeVuKk5nlHiXp+APNn0Y3pC1Iwpwn44JGqrQCsWqmBw=";',
            config_rs,
        )
        self.assertRegex(
            config_rs,
            r"pub static ref DEFAULT_SETTINGS:\s*RwLock<HashMap<String,\s*String>>\s*=\s*Default::default\(\);",
        )

    def test_build_workflow_does_not_embed_private_server(self):
        workflow = (ROOT / ".github/workflows/agent-mcp-build.yml").read_text(encoding="utf-8")
        for forbidden in (
            "agent-mcp-server.diff",
            "server-config.json",
            "SERVER-CONFIG.json",
            "verify_server_config.py",
        ):
            self.assertNotIn(forbidden, workflow)


if __name__ == "__main__":
    unittest.main()
