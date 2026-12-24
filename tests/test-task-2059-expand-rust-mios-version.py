#!/usr/bin/env python3
"""task_2059: mios-version-check covers every check_version_ssot surface; bash delegates under the toggle."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUSTBIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def build_bin():
    env = dict(os.environ, PATH=RUSTBIN + os.pathsep + os.environ["PATH"], CARGO_BUILD_JOBS="4")
    env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-s-t2059/target")
    subprocess.run(["cargo", "build", "-p", "mios-version-check"], cwd=ROOT / "tools/native",
                   env=env, check=True, capture_output=True)
    hits = sorted(Path(env["CARGO_TARGET_DIR"]).glob("*/debug/mios-version-check")) + \
        [Path(env["CARGO_TARGET_DIR"]) / "debug/mios-version-check"]
    return next(p for p in hits if p.is_file())


def make_root(parent, ver="1.2.3"):
    r = Path(parent)
    (r / "usr/share/mios").mkdir(parents=True)
    (r / "usr/lib").mkdir(parents=True)
    (r / "tools/native/crate-a").mkdir(parents=True)
    (r / "VERSION").write_text(ver + "\n")
    (r / "usr/share/mios/mios.toml").write_text(
        f'[meta]\nmios_version = "{ver}"\n[versions]\nfedora = "45"\n[migration]\nuse_rust_version_check = false\n')
    (r / "Containerfile").write_text(f"ARG MIOS_VERSION={ver}\n")
    (r / "Containerfile.alt").write_text(f"ARG MIOS_VERSION={ver}\n")
    (r / "tools/native/Cargo.toml").write_text(f'[workspace.package]\nversion = "{ver}"\n')
    (r / "tools/native/crate-a/Cargo.toml").write_text(f'[package]\nname = "a"\nversion = "{ver}"\n')
    (r / "usr/lib/os-release").write_text(
        f'VERSION="{ver}"\nVERSION_ID="45"\nPLATFORM_ID="platform:f45"\nPRETTY_NAME="MiOS {ver}"\n'
        f'CPE_NAME="cpe:/o:x:mios:{ver}"\nBUILD_ID="{ver}"\nIMAGE_VERSION="{ver}"\nOSTREE_VERSION="{ver}"\n')
    return r


def sub(path, old, new):
    t = path.read_text()
    assert old in t, (path, old)
    path.write_text(t.replace(old, new))


class VersionCheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = build_bin()

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-vc-", dir="/var/tmp")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.r = make_root(Path(self.tmp) / "root")

    def run_bin(self):
        p = subprocess.run([str(self.bin)], env=dict(os.environ, MIOS_DRIFT_ROOT=str(self.r)),
                           capture_output=True, text=True)
        return p.returncode, p.stderr

    def test_clean_tree_passes(self):
        self.assertEqual(self.run_bin()[0], 0)

    def test_every_surface_mismatch_is_raised(self):
        r = self.r
        cases = {
            "VERSION file": lambda: (r / "VERSION").write_text("9.9.9\n"),
            "Containerfile.alt ARG MIOS_VERSION": lambda: sub(r / "Containerfile.alt", "1.2.3", "9.9.9"),
            "os-release VERSION =": lambda: sub(r / "usr/lib/os-release", 'VERSION="1.2.3"', 'VERSION="9.9.9"'),
            "os-release BUILD_ID": lambda: sub(r / "usr/lib/os-release", 'BUILD_ID="1.2.3"', 'BUILD_ID="9.9.9"'),
            "os-release IMAGE_VERSION": lambda: sub(r / "usr/lib/os-release", 'IMAGE_VERSION="1.2.3"', 'IMAGE_VERSION="9.9.9"'),
            "os-release OSTREE_VERSION": lambda: sub(r / "usr/lib/os-release", 'OSTREE_VERSION="1.2.3"', 'OSTREE_VERSION="9.9.9"'),
            "os-release PRETTY_NAME": lambda: sub(r / "usr/lib/os-release", "MiOS 1.2.3", "MiOS 9.9.9"),
            "os-release CPE_NAME": lambda: sub(r / "usr/lib/os-release", ":mios:1.2.3", ":mios:9.9.9"),
            # The bash sed keeps the whole line when its marker is gone, so the line is still raised.
            "os-release PRETTY_NAME version = [PRETTY_NAME=": lambda: sub(r / "usr/lib/os-release", "MiOS 1.2.3", "Other 1.2.3"),
            "os-release CPE_NAME version = [CPE_NAME=": lambda: sub(r / "usr/lib/os-release", ":mios:1.2.3", ":other:1.2.3"),
            "os-release VERSION_ID": lambda: sub(r / "usr/lib/os-release", 'VERSION_ID="45"', 'VERSION_ID="1.2.3"'),
            "os-release PLATFORM_ID": lambda: sub(r / "usr/lib/os-release", "platform:f45", "platform:f44"),
            "tools/native/crate-a/Cargo.toml version": lambda: sub(r / "tools/native/crate-a/Cargo.toml", "1.2.3", "9.9.9"),
            "tools/native/Cargo.toml version": lambda: sub(r / "tools/native/Cargo.toml", "1.2.3", "9.9.9"),
        }
        for needle, mutate in cases.items():
            with self.subTest(needle):
                shutil.rmtree(self.r)
                make_root(self.r)
                mutate()
                rc, err = self.run_bin()
                self.assertEqual(rc, 1, err)
                self.assertIn(needle, err)

    def test_unparseable_ssot_is_an_error(self):
        (self.r / "usr/share/mios/mios.toml").write_text("[meta]\n")
        rc, err = self.run_bin()
        self.assertNotEqual(rc, 0)
        self.assertIn("empty/unparseable", err)


class BashDelegation(unittest.TestCase):
    def harness(self, root, toggle, fake_bin):
        src = (ROOT / "automation/98-drift-checks.sh").read_text()
        funcs = []
        for name in ("native_bin", "_cargo_manifest_version_drift", "check_version_ssot"):
            start = src.index(f"\n{name}() {{") + 1
            end = src.index("\n}\n", start) + 3
            funcs.append(src[start:end])
        gate = Path(root) / "gate"
        gate.write_text("#!/bin/sh\nexit 0\n")
        gate.chmod(0o755)
        sh = (f'ROOT="{root}"\n_violation(){{ echo "VIOLATION: $*"; }}\n_gate_bin(){{ echo {gate}; }}\n'
              + "\n".join(funcs) + "\ncheck_version_ssot\n")
        env = dict(os.environ, MIOS_VERSION_CHECK_BIN=str(fake_bin))
        env.pop("MIOS_NATIVE_BIN_DIR", None)
        return subprocess.run(["bash", "-c", sh], env=env, capture_output=True, text=True, cwd=root)

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-vc-", dir="/var/tmp")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.r = make_root(Path(self.tmp) / "root")
        self.fake = Path(self.tmp) / "fake-vc"
        self.fake.write_text("#!/bin/sh\necho '    fake-rust-surface drift' >&2\nexit 1\n")
        self.fake.chmod(0o755)

    def test_toggle_on_delegates_to_binary(self):
        sub(self.r / "usr/share/mios/mios.toml", "use_rust_version_check = false", "use_rust_version_check = true")
        p = self.harness(self.r, True, self.fake)
        self.assertIn("fake-rust-surface drift", p.stdout + p.stderr)
        self.assertIn("VIOLATION", p.stdout)

    def test_toggle_off_keeps_bash_path_green_and_ignores_binary(self):
        p = self.harness(self.r, False, self.fake)
        self.assertNotIn("fake-rust-surface", p.stdout + p.stderr)
        self.assertNotIn("VIOLATION", p.stdout, p.stderr)

    def test_toggle_off_bash_path_still_catches_drift(self):
        sub(self.r / "usr/lib/os-release", "MiOS 1.2.3", "MiOS 9.9.9")
        p = self.harness(self.r, False, self.fake)
        self.assertIn("VIOLATION", p.stdout)

    def test_bash_path_raises_an_os_release_line_that_lost_its_marker(self):
        """The wording the Rust port has to reproduce (its own case is in VersionCheck)."""
        for old, new, needle in (("MiOS 1.2.3", "Other 1.2.3", "os-release PRETTY_NAME version = [PRETTY_NAME="),
                                 (":mios:1.2.3", ":other:1.2.3", "os-release CPE_NAME version = [CPE_NAME=")):
            with self.subTest(needle):
                shutil.rmtree(self.r)
                make_root(self.r)
                sub(self.r / "usr/lib/os-release", old, new)
                p = self.harness(self.r, False, self.fake)
                self.assertIn(needle, p.stdout + p.stderr)
                self.assertIn("VIOLATION", p.stdout)

    def delegated(self, body):
        toml = self.r / "usr/share/mios/mios.toml"
        toml.write_text(toml.read_text().replace("use_rust_version_check = false", "use_rust_version_check = true"))
        self.fake.write_text(body)
        return self.harness(self.r, True, self.fake)

    def test_delegated_binary_that_gives_no_verdict_is_a_violation(self):
        """A binary that cannot run, crashes, or exits 1 with no line has checked nothing."""
        for body in ("#!/bin/sh\necho 'ERROR: cannot read' >&2\nexit 2\n", "#!/bin/sh\nexit 126\n", "#!/bin/sh\nexit 1\n"):
            with self.subTest(body):
                p = self.delegated(body)
                self.assertIn("without a verdict", p.stdout + p.stderr)
                self.assertIn("VIOLATION", p.stdout)
                self.assertNotIn("== mios.toml [meta].mios_version", p.stdout)

    def test_delegated_clean_binary_passes(self):
        p = self.delegated("#!/bin/sh\necho '[mios-version-check] PASS: version SSOT verified'\nexit 0\n")
        self.assertNotIn("VIOLATION", p.stdout, p.stderr)
        self.assertIn("== mios.toml [meta].mios_version", p.stdout)


if __name__ == "__main__":
    unittest.main()
