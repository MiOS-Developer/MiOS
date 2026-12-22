# AI-hint: Regression checks for fleet image runtime ownership, service recipes and the bounded Firecrawl ELF repair.
# AI-related: /usr/share/mios/mios.toml, /usr/share/mios/webtools/firecrawl.Containerfile, /usr/share/mios/crawl4ai/Containerfile, /usr/share/mios/sys/Containerfile, /usr/libexec/mios/mios-os-recipe
# AI-functions: TestRuntimeSsot, TestServiceStatus, TestFirecrawlRepair, TestStealthBrowserFetch, TestCodemodePaths
from __future__ import annotations

import hashlib
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
sys.path.insert(0, str(ROOT / "usr/lib/mios"))


def module(name, relative):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / relative))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    value = importlib.util.module_from_spec(spec)
    loader.exec_module(value)
    return value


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
        recipe = module("mios_recipe_test", "usr/libexec/mios/mios-os-recipe")
        command = SSOT["recipes"]["service-status"]["linux"]
        with tempfile.TemporaryDirectory(prefix="mios-recipe-test-") as tmp:
            d = Path(tmp)
            sentinel, log = d / "injected", d / "calls.jsonl"
            stub = d / "systemctl"
            stub.write_text("#!/usr/bin/python3\nimport os,json,sys\nwith open(os.environ['MIOS_TEST_RECIPE_LOG'],'a') as f:f.write(json.dumps(sys.argv[1:])+'\\n')\nif sys.argv[1:3]==['is-active','mios-inactive']:raise SystemExit(3)\n")
            stub.chmod(0o755)
            for unit in ("mios-agent-pipe", "mios-agent-pipe.service", "mios-inactive",
                         "mios-agent-pipe; touch " + str(sentinel), "literal unit with spaces"):
                with self.subTest(unit=unit):
                    log.write_text("")
                    argv, _ = recipe._build_argv(command, {"service": unit}, ["service"], windows=False)
                    result = subprocess.run(argv, env=dict(os.environ, PATH=str(d) + ":" + os.environ["PATH"],
                                                           MIOS_TEST_RECIPE_LOG=str(log)), capture_output=True, text=True)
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
        self.code = code
        self.space = {}
        exec(compile(code.split("\narch=platform.machine()", 1)[0], "firecrawl.Containerfile", "exec"), self.space)

    @staticmethod
    def elf(machine, flags, kind=0x6474e551):
        # A miniature ELF tests the real parser, without shipping a native artifact.
        data = bytearray(120)
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<H", data, 18, machine)
        struct.pack_into("<Q", data, 32, 64)
        struct.pack_into("<HH", data, 54, 56, 1)
        struct.pack_into("<II", data, 64, kind, flags)
        return bytes(data)

    def build_step(self, machine, artifacts, **pins):
        """Runs the whole build script on a fixture tree; returns the bytes it leaves behind."""
        code = self.code
        for name, data in pins.items():
            self.assertEqual(code.count(name + '="'), 1)
            code = code.replace(f'{name}="{self.space[name]}"', f'{name}="{hashlib.sha256(data).hexdigest()}"')
        with tempfile.TemporaryDirectory(prefix="mios-koffi-test-") as tmp:
            paths = []
            for version, directory, data in artifacts:
                paths.append(Path(tmp) / f"koffi@{version}/node_modules/koffi/build/koffi/{directory}/koffi.node")
                paths[-1].parent.mkdir(parents=True)
                paths[-1].write_bytes(data)
            self.assertIn("/app/node_modules/.pnpm", code)
            with patch("platform.machine", return_value=machine), patch("builtins.print"):
                exec(compile(code.replace("/app/node_modules/.pnpm", tmp), "firecrawl.Containerfile", "exec"), {})
            return [p.read_bytes() for p in paths]

    def test_unknown_and_corrupt_artifacts_are_rejected(self):
        for data in (b"", b"not ELF", b"\x7fELF\x02\x01" + bytes(400)):
            with self.assertRaises(ValueError):
                self.space["prepare"](data)

    def test_exact_elf_permission_change_and_idempotence(self):
        source, target = self.elf(62, 7), self.elf(62, 6)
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

    def test_build_step_accepts_only_the_pinned_binary_of_each_architecture(self):
        x64, fixed, arm = self.elf(62, 7), self.elf(62, 6), self.elf(183, 6)
        pins = {"ORIGINAL": x64, "PREPARED": fixed, "ARM64": arm}
        both = [("2.9.0", "linux_x64", x64), ("2.9.0", "linux_arm64", arm)]
        self.assertEqual(self.build_step("x86_64", both, **pins), [fixed, arm])
        for machine in ("aarch64", "arm64"):
            self.assertEqual(self.build_step(machine, both, **pins), [x64, arm])
        # Negative controls: another version, a missing or doubled artifact, an unknown host.
        for machine, artifacts in (("aarch64", [("2.9.1", "linux_arm64", arm)]), ("aarch64", both[:1]), ("x86_64", both[1:]),
                                   ("x86_64", [("2.9.1", "linux_x64", x64)]), ("riscv64", both), ("aarch64", [])):
            with self.subTest(machine=machine, artifacts=[a[:2] for a in artifacts]), self.assertRaises(SystemExit):
                self.build_step(machine, artifacts, **pins)
        # An unpinned binary is refused even when its ELF header is right.
        for machine, directory, data in (("aarch64", "linux_arm64", arm), ("x86_64", "linux_x64", x64)):
            with self.assertRaisesRegex(ValueError, "unrecognized"):
                self.build_step(machine, [("2.9.0", directory, data)])

    def test_pinned_arm64_binary_still_needs_the_right_header(self):
        for data, reason in ((self.elf(62, 6), "machine 183"), (self.elf(183, 7), "GNU_STACK"), (self.elf(183, 6, kind=1), "GNU_STACK"),
                             (b"\x7fELF\x01\x01" + bytes(114), "ELF64"), (self.elf(183, 6)[:100], "program headers")):
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                self.build_step("aarch64", [("2.9.0", "linux_arm64", data)], ARM64=data)


class TestStealthBrowserFetch(unittest.TestCase):
    @staticmethod
    def steps(image, text):
        lines = (ROOT / f"usr/share/mios/{image}/Containerfile").read_text().replace("\\\n", " ").splitlines()
        return [line[4:] for line in lines if line.startswith("RUN ") and text in line]

    def fetch(self, machine, output, code):
        """Runs the crawl4ai image's fetch instruction with a stub `python` and `uname`."""
        step, = self.steps("crawl4ai", "camoufox fetch")
        with tempfile.TemporaryDirectory(prefix="mios-fetch-test-") as tmp:
            for name, body in (("python", 'printf "%s\\n" "$FETCH_OUTPUT"; exit "$FETCH_CODE"'), ("uname", 'echo "$FETCH_MACHINE"')):
                (Path(tmp) / name).write_text("#!/bin/sh\n" + body + "\n")
                (Path(tmp) / name).chmod(0o755)
            env = dict(os.environ, PATH=tmp + ":" + os.environ["PATH"], FETCH_OUTPUT=output, FETCH_CODE=str(code), FETCH_MACHINE=machine)
            return subprocess.run(["/bin/sh", "-c", step], env=env, capture_output=True, text=True)

    def test_only_a_missing_aarch64_build_is_tolerated(self):
        missing = ("MissingRelease: No matching release found for lin arm64 in the supported range.",
                   "UnsupportedArchitecture: Architecture arm64 is not supported for lin",
                   "v159.0-beta.48, the browser this camoufox release pairs with, is not in\nOfficial's releases. Run 'camoufox sync' and try again.",
                   "Official... Error: Architecture arm64 is not supported\nfor lin\nSynced 0 versions from 0 repos.\nVersion 'official' not found in cache.")
        broken = ("Error: 403 Client Error: Forbidden for url: https://example.invalid", "Traceback: disk full",
                  "Error: 502 Server Error for url: https://example.invalid\nVersion 'official' not found in cache.",
                  *(f"Official... Error: {error}\nSynced 0 versions from 0 repos.\n{missing[2]}" for error in (
                      "('Connection aborted.', ConnectionResetError(104, 'Connection reset by peer'))",
                      "Response ended prematurely", "Expecting value: line 1 column 1 (char 0)")))
        for output in missing:
            result = self.fetch("aarch64", output, 1)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("WARN: no aarch64 stealth build", result.stderr)
        for machine, outputs in (("x86_64", missing + broken), ("aarch64", broken)):
            for output in outputs:
                with self.subTest(machine=machine, output=output):
                    result = self.fetch(machine, output, 3)
                    self.assertEqual(result.returncode, 3)
                    self.assertIn(output, result.stderr)
        for machine in ("x86_64", "aarch64"):
            result = self.fetch(machine, "installed", 0)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "installed\n", ""))

    def test_the_combined_image_fetches_the_same_way_and_has_the_fallback(self):
        step, = self.steps("sys", "camoufox fetch")
        self.assertEqual([step.removeprefix('PATH="/opt/crawl4ai-venv/bin:$PATH"; ')], self.steps("crawl4ai", "camoufox fetch"))
        fallback, = self.steps("sys", "playwright install firefox")
        with tempfile.TemporaryDirectory(prefix="mios-fallback-test-") as tmp:
            for name, body in (("playwright", 'echo "$@"; exit 7'), ("uname", 'echo "$FETCH_MACHINE"')):
                (Path(tmp) / name).write_text("#!/bin/sh\n" + body + "\n")
                (Path(tmp) / name).chmod(0o755)
            for machine, expected in (("x86_64", (0, "")), ("aarch64", (7, "install firefox\n"))):
                env = dict(os.environ, PATH=tmp + ":" + os.environ["PATH"], FETCH_MACHINE=machine)
                result = subprocess.run(["/bin/sh", "-c", fallback.replace("/opt/crawl4ai-venv/bin", tmp)], env=env, capture_output=True, text=True)
                self.assertEqual((result.returncode, result.stdout), expected)


class TestCodemodePaths(unittest.TestCase):
    def test_layered_paths_and_explicit_workspace_are_shared(self):
        code = module("mios_codemode_paths_test", "usr/libexec/mios/mios-coderun-codemode")
        with patch.dict(os.environ, {"HOME": "/fixture/home"}, clear=True), patch.object(code.mios_toml, "load_merged", return_value={"paths": {"coderun_workspace_root": "~/custom"}}):
            self.assertEqual(code._resolve_workspace_root({}), "/fixture/home/custom")
            self.assertEqual(code._resolve_workspace_root({"workspace_root": "/fixture/config"}), "/fixture/config")
            with patch.dict(os.environ, {"MIOS_CODERUN_WORKSPACE_ROOT": "/fixture/override"}):
                self.assertEqual(code._resolve_workspace_root({}), "/fixture/override")
            for value in ("relative", "/fixture/bad\npath", "/fixture/bad\rpath", "/fixture/bad:option"):
                with patch.dict(os.environ, {"MIOS_CODERUN_WORKSPACE_ROOT": value}):
                    with self.assertRaises(ValueError):
                        code._resolve_workspace_root({})


if __name__ == "__main__":
    unittest.main()
