# AI-hint: Regression checks for fleet image runtime ownership, service recipes and the bounded Firecrawl ELF repair.
# AI-related: /usr/share/mios/mios.toml, /usr/share/mios/webtools/firecrawl.Containerfile, /usr/libexec/mios/mios-os-recipe
# AI-functions: TestRuntimeSsot, TestServiceStatus, TestFirecrawlRepair, TestCodemodePaths
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[4]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def tool(name, *args, env):
    result = subprocess.run([str(ROOT / "tools/lib/miosd.sh"), name, *args], env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
    if result.returncode == 127:
        raise unittest.SkipTest(result.stderr.strip())
    return result


def executable(path, text):
    path.write_text(text)
    path.chmod(0o755)
    return path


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


class TestServiceStatus(unittest.TestCase):
    def test_real_recipe_preserves_each_literal_unit_argument(self):
        with tempfile.TemporaryDirectory(prefix="mios-recipe-test-") as tmp:
            d = Path(tmp)
            sentinel, log = d / "injected", d / "calls.jsonl"
            executable(d / "systemctl", "#!/usr/bin/python3\nimport os,json,sys\nwith open(os.environ['MIOS_TEST_RECIPE_LOG'],'a') as f:f.write(json.dumps(sys.argv[1:])+'\\n')\nif sys.argv[1:3]==['is-active','mios-inactive']:raise SystemExit(3)\n")
            for unit in ("mios-agent-pipe", "mios-agent-pipe.service", "mios-inactive",
                         "mios-agent-pipe; touch " + str(sentinel), "literal unit with spaces"):
                with self.subTest(unit=unit):
                    log.write_text("")
                    result = tool("mios-os-recipe", "service-status", "service=" + unit,
                                  env=dict(os.environ, PATH=str(d) + ":" + os.environ["PATH"],
                                           MIOS_TOML=str(ROOT / "usr/share/mios/mios.toml"),
                                           MIOS_TEST_RECIPE_LOG=str(log)))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    calls = [json.loads(line) for line in log.read_text().splitlines()]
                    self.assertEqual(len(calls), 2)
                    self.assertEqual(calls[0], ["is-active", unit])
                    self.assertEqual(calls[1][:2], ["show", unit])
                    self.assertFalse(sentinel.exists())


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


class TestCodemodePaths(unittest.TestCase):
    def test_layered_paths_and_explicit_workspace_are_shared(self):
        with tempfile.TemporaryDirectory(prefix="mios-codemode-test-") as tmp:
            d = Path(tmp)
            home, config, shared = d / "home", d / "mios.toml", d / "shared"
            home.mkdir()
            session = executable(d / "session", "#!/bin/sh\nprintf %s \"$MIOS_CODERUN_WORKSPACE_ROOT\" > \"$MIOS_TEST_SHARED\"\n")
            # The sandbox never runs, so the tool stops once the snippet is in the workspace.
            podman = executable(d / "podman", "#!/bin/sh\nexit 1\n")

            def start(paths, code_mode="", **extra):
                shared.unlink(missing_ok=True)
                config.write_text("[paths]\n" + paths + "\n[code_mode]\nenable = true\n" + code_mode + "\n")
                env = {k: v for k, v in os.environ.items()
                       if k not in ("MIOS_CODERUN_WORKSPACE_ROOT", "MIOS_CODEMODE_WORKSPACE_ROOT")}
                env.update(HOME=str(home), MIOS_TOML=str(config), MIOS_VENDOR_TOML=str(config),
                           MIOS_VENDOR_TOML_D=str(d / "none"), MIOS_HOST_TOML=str(d / "none"),
                           MIOS_HOST_TOML_D=str(d / "none"), MIOS_USER_TOML=str(d / "none"),
                           MIOS_USER_TOML_D=str(d / "none"), MIOS_PODMAN_BIN=str(podman),
                           MIOS_CODERUN_SESSION_BIN=str(session), MIOS_TEST_SHARED=str(shared), **extra)
                return tool("mios-coderun-codemode", "--session", "proof", "--code", "print(1)", env=env)

            paths = 'coderun_workspace_root = "~/custom"'
            configured = f'workspace_root = "{d}/config"'
            override = {"MIOS_CODERUN_WORKSPACE_ROOT": str(d / "override")}
            for args, extra, root in (((paths,), {}, home / "custom"),
                                      ((paths, configured), {}, d / "config"),
                                      ((paths, configured), override, d / "override")):
                with self.subTest(root=root.name):
                    result = start(*args, **extra)
                    self.assertEqual(result.returncode, 126, result.stdout + result.stderr)
                    self.assertIn("refusing unsandboxed run", json.loads(result.stdout)["error"])
                    self.assertEqual(shared.read_text(), str(root))
                    self.assertEqual([p.read_text() for p in root.glob("cm-*/snippet.py")], ["print(1)"])
            for value in ("relative", f"{d}/bad\npath", f"{d}/bad\rpath", f"{d}/bad:option"):
                with self.subTest(value=value):
                    result = start(paths, MIOS_CODERUN_WORKSPACE_ROOT=value)
                    self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                    self.assertIn("workspace path must be absolute", json.loads(result.stdout)["error"])
                    self.assertFalse(shared.exists())
            self.assertEqual(list(d.glob("bad*")), [])


if __name__ == "__main__":
    unittest.main()
