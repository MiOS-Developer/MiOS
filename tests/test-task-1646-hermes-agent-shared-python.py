#!/usr/bin/env python3
"""task 1646: phase 72 builds the shared agent venv from a hash-locked, offline wheel set."""
import hashlib, os, platform, re, subprocess, sys, tarfile, tempfile, unittest
from importlib import metadata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "72-hermes-agent.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"


def locked_fn():
    m = re.search(r"# LOCKED-INSTALL-BEGIN\n(.*)# LOCKED-INSTALL-END", SCRIPT.read_text(), re.S)
    return m.group(1) if m else None


class Harness:
    def __init__(self, tc, lock_text):
        self.tmp = tempfile.TemporaryDirectory()
        tc.addCleanup(self.tmp.cleanup)
        t = Path(self.tmp.name)
        (t / "venv" / "bin").mkdir(parents=True)
        (t / "venv" / "bin" / "python3").symlink_to(sys.executable)
        self.log = t / "pip.log"
        pip = t / "venv" / "bin" / "pip"
        pip.write_text(f'#!/bin/sh\necho "$@" >> {self.log}\n')
        pip.chmod(0o755)
        self.lock = t / "req.lock"
        self.lock.write_text(lock_text)
        self.sbom = t / "sbom"

    def run(self):
        fn = locked_fn()
        if fn is None:
            return None
        t = Path(self.tmp.name)
        prog = ("mios_err(){ echo \"$*\" >&2; }\nget_package_list_setting(){ :; }\n"
                f"VENV_DIR={t/'venv'}\nINSTALL_TARGET=(-e {t})\n" + fn + "_locked_install\n")
        env = dict(os.environ, MIOS_HERMES_LOCK=str(self.lock), MIOS_AGENT_SBOM_DIR=str(self.sbom))
        return subprocess.run(["bash", "-c", prog], env=env, capture_output=True, text=True)


def good_lock():
    v = metadata.version("pip")
    return f"pip=={v} \\\n    --hash=sha256:{'0'*64}\n"


class LockedInstall(unittest.TestCase):
    def test_locked_install_flags_and_sbom(self):
        h = Harness(self, good_lock())
        r = h.run()
        self.assertIsNotNone(r, "no LOCKED-INSTALL block in 72-hermes-agent.sh")
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = h.log.read_text().splitlines()
        self.assertEqual(len(calls), 2)
        for c in calls:
            self.assertIn("--no-index", c)
            self.assertIn("--no-deps", c)
        self.assertIn("--require-hashes", calls[0])
        self.assertIn("--only-binary=:all:", calls[0])
        sbom = (h.sbom / "agent-venv-packages.txt").read_text()
        self.assertIn(f"pip=={metadata.version('pip')}", sbom)
        self.assertRegex(sbom, r"# sha256 [0-9a-f]{64}\n$")

    def test_sbom_is_deterministic(self):
        a, b = Harness(self, good_lock()), Harness(self, good_lock())
        self.assertEqual(a.run().returncode, 0)
        self.assertEqual(b.run().returncode, 0)
        self.assertEqual((a.sbom / "agent-venv-packages.txt").read_text(),
                         (b.sbom / "agent-venv-packages.txt").read_text())

    def test_rejects_lock_without_hashes(self):
        r = Harness(self, f"pip=={metadata.version('pip')}\n").run()
        self.assertIsNotNone(r)
        self.assertNotEqual(r.returncode, 0)

    def test_rejects_venv_drift_from_lock(self):
        r = Harness(self, "pip==0.0.1 \\\n    --hash=sha256:" + "0" * 64 + "\n").run()
        self.assertIsNotNone(r)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("differs from lock", r.stderr)


LOCK = ROOT / "usr" / "share" / "mios" / "agents" / "requirements.lock"
VENDORED = ROOT / "usr" / "share" / "mios" / "vendored"


def lock_entries():
    out = []
    for line in LOCK.read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            out.append((line.split()[0], set(re.findall(r"--hash=sha256:([0-9a-f]{64})", line)), line))
    return out


class LockFile(unittest.TestCase):
    def test_lock_exists_and_every_pin_is_hashed(self):
        self.assertTrue(LOCK.is_file(), "requirements.lock missing")
        ents = lock_entries()
        self.assertGreater(len(ents), 20)
        for pin, hashes, line in ents:
            self.assertRegex(pin, r"^[A-Za-z0-9._-]+==[^=<>~]+$", line)
            self.assertTrue(hashes, f"{pin} has no hash")

    def test_lock_hashes_match_vendored_wheels(self):
        have = set()
        for tar in sorted(VENDORED.glob("wheels-*.tar")):
            with tarfile.open(tar) as t:
                for m in t:
                    if m.name.endswith(".whl"):
                        have.add(hashlib.sha256(t.extractfile(m).read()).hexdigest())
        self.assertTrue(have)
        for pin, hashes, _ in lock_entries():
            self.assertTrue(hashes <= have, f"{pin}: hash not in any vendored wheel")

    def test_lock_pins_agree_with_requirements(self):
        names = [p.split("==")[0] for p, _, _ in lock_entries()]
        self.assertIn("openai==2.24.0", [p for p, _, _ in lock_entries()])
        multi = {n for n in names if names.count(n) > 1}
        for pin, _, line in lock_entries():
            if pin.split("==")[0] in multi:
                self.assertIn("platform_machine==", line, f"{pin}: duplicate name without arch marker")

    def test_other_arch_marker_entries_skipped_by_drift_check(self):
        other = "aarch64" if platform.machine() != "aarch64" else "x86_64"
        lock = good_lock().replace("\\\n", f'; platform_machine=="{platform.machine()}" \\\n')
        lock += f'pip==0.0.1 ; platform_machine=="{other}" --hash=sha256:{"1"*64}\n'
        r = Harness(self, lock).run()
        self.assertEqual(r.returncode, 0, r.stderr)
        h = Harness(self, good_lock() + f'pip==0.0.1 ; platform_machine=="{platform.machine()}" --hash=sha256:{"1"*64}\n')
        self.assertNotEqual(h.run().returncode, 0)


class Wiring(unittest.TestCase):
    def test_toml_declares_lock(self):
        self.assertRegex(TOML.read_text(), r'(?m)^python_lock\s*=\s*"[^"]+requirements\.lock"')

    def test_offline_bake_fails_without_lock(self):
        s = SCRIPT.read_text()
        self.assertIn("offline bakes require the hash-locked wheel set", s)
        self.assertIn('[ -n "${_venv_pip_ok}" ] && break', s)


if __name__ == "__main__":
    unittest.main()
