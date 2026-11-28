"""Offline checks for the Compose examples and certificate publication."""

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import ssl
import subprocess
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
PACKAGING = ROOT / "packaging" / "docker"
spec = importlib.util.spec_from_file_location("publisher", PACKAGING / "certbot-publish.py")
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)


def issue(folder, name):
    folder.mkdir(exist_ok=True)
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=" + name, "-out", folder / "fullchain.pem", "-keyout", folder / "privkey.pem"],
        check=True, stderr=subprocess.DEVNULL,
    )


class ComposeTests(unittest.TestCase):
    def test_https_examples_use_the_checkout_image_and_only_publish_https(self):
        version = re.search(r'^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(), re.M)[1]
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "omnimem.env").write_text("MCP_AUTH_TOKEN=compose-check\n")
            for filename in ("compose.acme.yml", "compose.certbot.yml"):
                shutil.copyfile(PACKAGING / filename, folder / filename)
                rendered = subprocess.check_output(
                    ["docker", "compose", "-f", filename, "config", "--format", "json"],
                    cwd=folder, env={**os.environ, "DOMAIN": "omnimem.test", "EMAIL": "a@example.test"},
                )
                services = json.loads(rendered)["services"]
                service = services["omnimem"]
                self.assertEqual(service["image"], "omnimem-server:" + version)
                self.assertEqual(service["pull_policy"], "never")
                self.assertEqual([(p["published"], p["target"]) for p in service["ports"]], [("443", 8765)])
                env = service["environment"]
                if "certbot" in services:
                    self.assertNotIn("MCP_ACME_DOMAIN", env)
                    self.assertEqual(env["MCP_TLS_CERT"], "/tls/identity.pem")
                    self.assertEqual(env["MCP_TLS_KEY"], env["MCP_TLS_CERT"])
                else:
                    self.assertEqual(env["MCP_ACME_DOMAIN"], "omnimem.test")

    def test_a_legacy_pair_survives_an_interrupted_or_mismatched_renewal(self):
        owner = (os.getuid(), os.getgid())
        with tempfile.TemporaryDirectory() as tmp:
            shared, live = Path(tmp) / "tls", Path(tmp) / "live"
            issue(shared, "old.test")
            target = shared / "identity.pem"
            publisher.publish_available(live, shared, owner)
            legacy = target.read_bytes()
            self.assertEqual(target.stat().st_mode & 0o777, 0o600)
            issue(live, "new.test")
            key = live / "privkey.pem"
            new_key = key.read_bytes()
            key.write_bytes((shared / "privkey.pem").read_bytes())
            with self.assertRaises(ssl.SSLError):
                publisher.publish_available(live, shared, owner)
            self.assertEqual(target.read_bytes(), legacy)
            key.write_bytes(new_key)
            with patch.object(os, "replace", side_effect=OSError("interrupted")):
                with self.assertRaises(OSError):
                    publisher.publish_available(live, shared, owner)
            self.assertEqual(target.read_bytes(), legacy)
            publisher.publish_available(live, shared, owner)
            self.assertEqual(target.read_bytes(), (live / "fullchain.pem").read_bytes() + b"\n" + new_key)
            self.assertEqual(list(shared.glob("*.new")), [])


if __name__ == "__main__":
    unittest.main()
