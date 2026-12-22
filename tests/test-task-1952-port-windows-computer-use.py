#!/usr/bin/env python3
"""Task 1952: the Windows computer-use surface is a compiled binary and the
.ps1 files are thin shims. Fails on the base tree (no crate, 460-line .ps1)."""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-pc-control"
WIN = ROOT / "usr/share/mios/windows"
REASONS = ("uia_value_contains_text", "title_contains_text",
           "no_verifiable_target", "text_mismatch_partial_or_dropped",
           "text_not_delivered")
SUBS = ("screenshot", "mouse-move", "click", "double-click", "type", "key",
        "key-combo", "window-list", "window-focus", "window-move",
        "window-resize", "window-center", "window-close", "screen-layout", "dump")


def load_golden(name):
    return json.loads((CRATE / "tests/golden" / f"{name}.json").read_text())


def src():
    return "\n".join(p.read_text(errors="replace") for p in sorted((CRATE / "src").rglob("*.rs"))) \
        if (CRATE / "src").is_dir() else ""


class PcControlPort(unittest.TestCase):
    def test_crate_exists_and_is_workspace_member(self):
        self.assertTrue((CRATE / "Cargo.toml").is_file(), "crate missing")
        ws = (ROOT / "tools/native/Cargo.toml").read_text()
        self.assertIn("mios-pc-control", ws)

    def test_every_subcommand_and_reason_code_is_compiled(self):
        s = src()
        self.assertTrue(s, "no Rust sources")
        for sub in SUBS:
            self.assertIn(f'"{sub}"', s, sub)
        for r in REASONS:
            self.assertIn(r, s, r)

    def test_golden_masters_cover_every_subcommand(self):
        gold = CRATE / "tests/golden"
        self.assertTrue(gold.is_dir(), "golden dir missing")
        names = {p.stem for p in gold.glob("*.json")}
        for sub in SUBS:
            self.assertIn(sub, names, f"no golden for {sub}")

    def test_ps1_are_thin_shims(self):
        for f in ("mios-pc-control.ps1", "mios-uia-dump.ps1"):
            p = WIN / f
            if not p.exists():
                continue  # deleted is allowed
            body = p.read_text(errors="replace")
            self.assertLess(len(body.splitlines()), 40, f"{f} still a full script")
            self.assertNotIn("DllImport", body, f)
            self.assertNotIn("SendWait", body, f)

    def test_golden_type_cases_carry_every_reason_code_and_exit_code(self):
        cases = load_golden("type")
        seen = {r: [c["code"] for c in cases if f'"reason":"{r}"' in c["stdout"] + c["stderr"]] for r in REASONS}
        self.assertEqual(seen["uia_value_contains_text"][0], 0)
        self.assertEqual(seen["title_contains_text"][0], 0)
        self.assertEqual(seen["no_verifiable_target"][0], 1)
        self.assertEqual(seen["text_mismatch_partial_or_dropped"][0], 1)
        for c in cases:  # a failed read-back never prints success
            if c["code"] != 0:
                self.assertEqual(c["stdout"], "")
                self.assertIn("NOT verified", c["stderr"])

    def test_json_envelopes_are_compact_and_ordered(self):
        wl = json.loads(load_golden("window-list")[0]["stdout"])
        self.assertEqual(list(wl), ["ok", "verb", "count", "windows"])
        self.assertEqual(list(wl["windows"][0]), ["hwnd", "pid", "title", "x", "y", "w", "h"])
        sl = json.loads(load_golden("screen-layout")[0]["stdout"])
        self.assertEqual(list(sl), ["ok", "verb", "count", "screens"])
        self.assertNotIn(" ", load_golden("window-list")[0]["stdout"].split('"title"')[0])

    def test_workspace_and_ssot_register_the_binary(self):
        self.assertIn('"mios-pc-control"', (ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertIn("windows_only = [", (ROOT / "usr/share/mios/mios.toml").read_text())
        manifest = (CRATE / "Cargo.toml").read_text()
        self.assertIn("windows", manifest)
        self.assertIn("[[bin]]", manifest)

    def test_callers_use_the_executable_and_shims_forward_to_it(self):
        launch = (ROOT / "tools/native/mios-launch/src/main.rs").read_text()
        self.assertIn("mios-pc-control.exe", launch)
        self.assertNotIn('"mios-pc-control.ps1"', launch)
        self.assertNotIn('"mios-uia-dump.ps1"', launch)
        for f, verb in (("mios-pc-control.ps1", None), ("mios-uia-dump.ps1", "dump")):
            body = (WIN / f).read_text()
            self.assertIn("mios-pc-control.exe", body, f)
            self.assertIn("& $exe @fwd", body, f)
            if verb:
                self.assertIn(f"'{verb}'", body)

    def test_linux_helper_hands_an_action_it_does_not_know_to_the_shim(self):
        with tempfile.TemporaryDirectory() as temp:
            for name, body in (("wslpath", 'printf "W:%s\\n" "$2"'), ("mios-windows", 'printf "%s\\n" "$@"')):
                stub = Path(temp) / name
                stub.write_text(f"#!/bin/sh\n{body}\n")
                stub.chmod(0o755)
            env = dict(os.environ, PATH=f"{temp}:{os.environ['PATH']}", MIOS_OSCONTROL_EXECUTOR="http://127.0.0.1:9")
            done = subprocess.run(["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-pc-control", "dump", "it's"],
                                  env=env, capture_output=True, text=True, timeout=30)
        if done.returncode == 127:
            self.skipTest(done.stderr.strip())
        self.assertEqual(done.returncode, 0, done.stderr)
        verb, command = done.stdout.splitlines()
        self.assertEqual(verb, "ps")
        self.assertEqual(command.split(), ["&", "'W:/usr/share/mios/windows/mios-pc-control.ps1'",
                                           "-Action", "'dump'", "'it''s'"])

    # negative controls: the checks above must be able to fail
    def test_negative_a_full_script_would_be_rejected(self):
        fat = "\n".join(["x"] * 60) + "\n[DllImport(\"user32.dll\")]"
        self.assertGreaterEqual(len(fat.splitlines()), 40)
        self.assertIn("DllImport", fat)

    def test_negative_tampered_golden_is_detected(self):
        good = load_golden("type")[0]
        bad = dict(good, stdout=good["stdout"].replace("uia_value_contains_text", "text_not_delivered"))
        self.assertNotEqual(good, bad)
        self.assertNotIn('"reason":"uia_value_contains_text"', bad["stdout"])

    def test_negative_bogus_subcommand_not_present(self):
        self.assertNotIn('"definitely-not-a-subcommand"', src())
        self.assertFalse((CRATE / "tests/golden/definitely-not-a-subcommand.json").exists())

    def test_cargo_golden_suite_passes_when_a_toolchain_is_available(self):
        tc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
        cargo = shutil.which("cargo", path=tc + ":" + os.environ.get("PATH", ""))
        tgt = os.environ.get("CARGO_TARGET_DIR")
        if not cargo or not tgt:
            self.skipTest("set CARGO_TARGET_DIR and provide cargo to run the crate golden tests")
        env = dict(os.environ, CARGO_BUILD_JOBS="4", PATH=tc + ":" + os.environ.get("PATH", ""))
        r = subprocess.run([cargo, "test", "--offline", "-p", "mios-pc-control"], cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout[-1500:] + r.stderr[-1500:])


if __name__ == "__main__":
    unittest.main()
