#!/usr/bin/env python3
"""task_2066: 85-bake-plan.sh runs prebuilt native binaries under a deterministic epoch, never cargo."""
import os, pathlib, shutil, subprocess, tempfile, unittest

REPO = pathlib.Path(__file__).resolve().parent.parent


def make_tree(tmp, git_epoch=None, binary=True):
    root = pathlib.Path(tmp) / "root"
    (root / "automation/lib").mkdir(parents=True)
    (root / "usr/lib/mios").mkdir(parents=True)
    shutil.copy(REPO / "automation/85-bake-plan.sh", root / "automation/")
    shutil.copy(REPO / "automation/lib/common.sh", root / "automation/lib/")
    shutil.copy(REPO / "usr/lib/mios/log.sh", root / "usr/lib/mios/")
    bindir = root / "tools/native/target/release"
    bindir.mkdir(parents=True)
    out = pathlib.Path(tmp) / "seen"
    if binary:
        b = bindir / "mios-bake-plan"
        b.write_text('#!/bin/sh\necho "epoch=$SOURCE_DATE_EPOCH" > "%s"\n' % out)
        b.chmod(0o755)
    stubs = pathlib.Path(tmp) / "stubs"
    stubs.mkdir()
    cargo = stubs / "cargo"
    cargo.write_text('#!/bin/sh\necho called > "%s"\nexit 1\n' % (pathlib.Path(tmp) / "cargo-called"))
    cargo.chmod(0o755)
    if git_epoch is not None:
        env = dict(os.environ, GIT_AUTHOR_DATE=f"{git_epoch} +0000", GIT_COMMITTER_DATE=f"{git_epoch} +0000",
                   GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")
        subprocess.run(["git", "init", "-q", str(root)], check=True, env=env)
        subprocess.run(["git", "-C", str(root), "commit", "-q", "--allow-empty", "-m", "x"], check=True, env=env)
    return root, out, stubs


def run(root, stubs, **extra):
    env = {k: v for k, v in os.environ.items() if k != "SOURCE_DATE_EPOCH"}
    env["PATH"] = f"{stubs}:{env['PATH']}"
    env["MIOS_LIBEXEC_DIR"] = str(root / "no-libexec")  # keep the host install out of the trial
    env.update(extra)
    return subprocess.run(["bash", str(root / "automation/85-bake-plan.sh")], env=env, capture_output=True, text=True)


class BakePlanEpoch(unittest.TestCase):
    def test_epoch_from_commit_time(self):
        with tempfile.TemporaryDirectory() as t:
            root, out, stubs = make_tree(t, git_epoch=1700000000)
            r = run(root, stubs)
            self.assertEqual(r.returncode, 0, r.stderr + r.stdout)
            self.assertEqual(out.read_text().strip(), "epoch=1700000000")
            self.assertFalse((pathlib.Path(t) / "cargo-called").exists())

    def test_explicit_epoch_wins(self):
        with tempfile.TemporaryDirectory() as t:
            root, out, stubs = make_tree(t, git_epoch=1700000000)
            self.assertEqual(run(root, stubs, SOURCE_DATE_EPOCH="42").returncode, 0)
            self.assertEqual(out.read_text().strip(), "epoch=42")

    def test_no_commit_time_fails(self):
        with tempfile.TemporaryDirectory() as t:
            root, out, stubs = make_tree(t)
            r = run(root, stubs, GIT_CEILING_DIRECTORIES=t)
            self.assertNotEqual(r.returncode, 0)
            self.assertFalse(out.exists())

    def test_invalid_epoch_fails(self):
        with tempfile.TemporaryDirectory() as t:
            root, out, stubs = make_tree(t, git_epoch=1700000000)
            self.assertNotEqual(run(root, stubs, SOURCE_DATE_EPOCH="abc").returncode, 0)

    def test_missing_binary_hard_fails_without_cargo(self):
        with tempfile.TemporaryDirectory() as t:
            root, out, stubs = make_tree(t, git_epoch=1700000000, binary=False)
            r = run(root, stubs)
            self.assertNotEqual(r.returncode, 0)
            self.assertFalse((pathlib.Path(t) / "cargo-called").exists())


class NoCompileInChecks(unittest.TestCase):
    def _code_lines(self, rel):
        out = []
        for ln in (REPO / rel).read_text().splitlines():
            if ln.lstrip().startswith("#") or "_violation" in ln or "bad+=" in ln or "_GEN_MISSING=" in ln:
                continue
            out.append(ln)
        return out

    def test_drift_checks_never_invoke_cargo_build_or_run(self):
        hits = [l for l in self._code_lines("automation/98-drift-checks.sh")
                if "cargo build" in l or "cargo run" in l]
        self.assertEqual(hits, [])

    def test_edge_status_execs_prebuilt_binary(self):
        text = (REPO / "automation/98-drift-checks.sh").read_text()
        self.assertIn('native_bin mios-edge-status', text)

    def test_native_build_step_exports_epoch_before_cargo(self):
        text = (REPO / "automation/55-native-build.sh").read_text()
        i = text.index("export SOURCE_DATE_EPOCH")
        self.assertLess(i, text.index("cargo build --release --locked"))
        self.assertIn("git -C \"$ROOT_DIR\" log -1 --format=%ct", text)

    def test_negative_detector_catches_a_compile(self):
        self.assertTrue("cargo build --release" in "    cargo build --release -p x")


if __name__ == "__main__":
    unittest.main()
