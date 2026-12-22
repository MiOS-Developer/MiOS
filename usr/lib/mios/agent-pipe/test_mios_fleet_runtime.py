# AI-hint: Regression checks for fleet image runtime ownership and the bounded Firecrawl ELF repair.
# AI-related: /usr/share/mios/mios.toml, /usr/share/mios/webtools/firecrawl.Containerfile
# AI-functions: TestRuntimeSsot, TestFirecrawlRepair
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import struct
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[4]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


class TestRuntimeSsot(unittest.TestCase):
    def test_wallpaper_build_and_layer_shell_dependency(self):
        native = SSOT["build"]["native"]
        self.assertNotIn("mios-wallpaperd", native["windows_only"])
        self.assertIn("mios-wallpaperd", native["windows_shared"])
        self.assertIn("layer-shell-qt", SSOT["packages"]["hyprland"]["pkgs"])

    def test_socket_lifecycle_and_direct_start_use_same_unix_path(self):
        service = SSOT["units"]["mios-agent-pipe.service"]
        sock = SSOT["units"]["mios-agent-pipe.socket"]
        env = service["Service"]["Environment"]
        uds = next(v.split("=", 1)[1] for v in env if v.startswith("MIOS_AGENT_PIPE_SOCKET="))
        self.assertIn(uds, sock["Socket"]["ListenStream"])
        self.assertIn("127.0.0.1", sock["Socket"]["ListenStream"][0])
        self.assertEqual(sock["Socket"]["SocketMode"], "0660")
        self.assertEqual(sock["Socket"]["SocketUser"], service["Service"]["User"])
        self.assertIn("mios-agent-pipe.socket", service["Unit"]["Requires"])
        self.assertEqual(service["Service"]["Sockets"], "mios-agent-pipe.socket")
        self.assertEqual(service["Service"]["RuntimeDirectoryPreserve"], "yes")
        self.assertNotIn("PartOf", sock["Unit"])

    def test_firecrawl_uses_real_worker_processes(self):
        for name, entry in (("api", "dist/src/index.js"), ("worker", "dist/src/services/queue-worker.js")):
            cfg = SSOT["containers"]["mios-webtools-firecrawl-" + name]["Container"]
            self.assertEqual(cfg["Exec"], "node " + entry)
            shipped = (ROOT / f"usr/share/containers/systemd/mios-webtools-firecrawl-{name}.container").read_text()
            self.assertIn("Exec=node " + entry + "\n", shipped)

    def test_seccomp_init_permission_is_narrow(self):
        data = json.loads((ROOT / "etc/mios/containers/coderun-seccomp.json").read_text())
        grants = [rule for rule in data["syscalls"] if "signalfd4" in rule.get("names", [])]
        self.assertEqual(len(grants), 1)
        self.assertEqual(grants[0]["action"], "SCMP_ACT_ALLOW")
        self.assertNotEqual(data["defaultAction"], "SCMP_ACT_ALLOW")
        allows = {name for rule in data["syscalls"] if rule["action"] == "SCMP_ACT_ALLOW" for name in rule["names"]}
        self.assertNotIn("mount", allows)
        self.assertNotIn("bpf", allows)


class TestFirecrawlRepair(unittest.TestCase):
    def setUp(self):
        container = (ROOT / "usr/share/mios/webtools/firecrawl.Containerfile").read_text()
        code = container.split("RUN python3 - <<'MIOS_KOFFI_ELF'\n", 1)[1].split("\nMIOS_KOFFI_ELF", 1)[0]
        self.space = {}
        exec(compile(code.split("paths=list(", 1)[0], "firecrawl.Containerfile", "exec"), self.space)

    def test_unknown_and_corrupt_artifacts_are_rejected(self):
        for data in (b"", b"not ELF", b"\x7fELF\x02\x01" + bytes(400)):
            with self.assertRaises(ValueError):
                self.space["prepare"](data)

    def test_exact_elf_permission_change_and_idempotence(self):
        # A miniature ELF tests the real parser, without shipping a native artifact.
        source = bytearray(120)
        source[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<H", source, 18, 62)
        struct.pack_into("<Q", source, 32, 64)
        struct.pack_into("<HH", source, 54, 56, 1)
        struct.pack_into("<II", source, 64, 0x6474e551, 7)
        target = bytearray(source)
        struct.pack_into("<I", target, 68, 6)
        self.space["ORIGINAL"] = hashlib.sha256(source).hexdigest()
        self.space["PREPARED"] = hashlib.sha256(target).hexdigest()
        self.assertEqual(self.space["prepare"](bytes(source)), bytes(target))
        self.assertEqual(self.space["prepare"](bytes(target)), bytes(target))
        self.assertEqual([i for i, (a, b) in enumerate(zip(source, target)) if a != b], [68])

    def test_recognized_hash_does_not_bypass_invalid_elf_layout(self):
        for source in (bytes(120), b"\x7fELF\x02\x01" + bytes(114)):
            self.space["ORIGINAL"] = hashlib.sha256(source).hexdigest()
            with self.assertRaises(ValueError):
                self.space["prepare"](source)


if __name__ == "__main__":
    unittest.main()
