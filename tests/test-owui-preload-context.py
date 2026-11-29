#!/usr/bin/env python3
# AI-hint: Runs the pinned Open WebUI preload-context contract against modules read out of the SSOT-pinned upstream image: the patched middleware must pass it and the original must fail it.
# AI-related: tests/fixtures/owui/preload-context-contract.py, usr/share/mios/open-webui/patches/preload-context.patch, usr/share/mios/mios.toml [owui.preload_context], usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py
# AI-doc: usr/share/doc/mios/owui-preload-context.md
"""The preload-context patch, proven on the exact upstream release it was reviewed against.

The contract (tests/fixtures/owui/preload-context-contract.py) needs three modules: the
upstream middleware with the patch applied, the upstream misc helpers, and this tree's
gateway repair. The upstream two are not vendored. They are read out of the image that
[owui.preload_context].image pins, through a throwaway `podman run` that never pulls and
has no network, and both must hash to the recorded release before the patch is applied.

Not runnable here when no podman is usable or local container storage does not hold the
pinned image: the suite then skips with that reason, as the repo's other suites skip when
the host lacks what they exercise. MIOS_TEST_PODMAN_BIN selects the podman binary.
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
CONTRACT = ROOT / "tests/fixtures/owui/preload-context-contract.py"
GATEWAY = ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py"


def _pin() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
        return tomllib.load(fh)["owui"]["preload_context"]


def _podman():
    chosen = os.environ.get("MIOS_TEST_PODMAN_BIN") or shutil.which("podman")
    return chosen if chosen and os.access(chosen, os.X_OK) else None


def _podman_run_read(podman: str, image: str, path: str) -> bytes:
    """One file's bytes out of a local image: no pull, no network, nothing mounted."""
    result = subprocess.run([podman, "run", "--rm", "--pull=never", "--network=none",
                             "--entrypoint", "cat", image, path],
                            capture_output=True, timeout=300)
    if result.returncode != 0:
        raise AssertionError(f"cannot read {path} from {image}: "
                             + result.stderr.decode(errors="replace").strip()[-400:])
    return result.stdout


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class PreloadContextOnThePinnedRelease(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pin = _pin()
        podman = _podman()
        if podman is None:
            raise unittest.SkipTest("not runnable here: no usable podman (MIOS_TEST_PODMAN_BIN or PATH)")
        probe = subprocess.run([podman, "image", "exists", cls.pin["image"]],
                               capture_output=True, text=True, timeout=120)
        if probe.returncode != 0:
            raise unittest.SkipTest(f"not runnable here: {cls.pin['image']} is not in local container "
                                    "storage, and this suite never pulls")
        stage = tempfile.TemporaryDirectory(prefix="mios-owui-preload-")
        cls.addClassCleanup(stage.cleanup)
        cls.stage = Path(stage.name)
        cls.original = cls.stage / "middleware.before.py"
        cls.misc = cls.stage / "misc.py"
        cls.original.write_bytes(_podman_run_read(podman, cls.pin["image"], cls.pin["middleware"]))
        cls.misc.write_bytes(_podman_run_read(podman, cls.pin["image"], cls.pin["misc"]))
        # The patch names a/open_webui/utils/middleware.py; apply it exactly (no fuzz)
        # to a copy laid out under that path.
        tree = cls.stage / "apply"
        target = tree / "open_webui/utils/middleware.py"
        target.parent.mkdir(parents=True)
        shutil.copyfile(cls.original, target)
        cls.applied = subprocess.run(
            ["git", "apply", "--whitespace=nowarn", str(ROOT / cls.pin["patch"].lstrip("/"))],
            cwd=tree, capture_output=True, text=True, timeout=60,
            env=dict(os.environ, GIT_CEILING_DIRECTORIES=str(cls.stage)))
        cls.patched = cls.stage / "middleware.after.py"
        if cls.applied.returncode == 0:
            shutil.copyfile(target, cls.patched)

    def contract(self, middleware: Path) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, str(CONTRACT), "--middleware", str(middleware),
                               "--misc", str(self.misc), "--gateway", str(GATEWAY)],
                              capture_output=True, text=True, timeout=120)

    def test_image_modules_are_the_pinned_release(self):
        self.assertEqual(_sha256(self.original), self.pin["middleware_sha256"])
        self.assertEqual(_sha256(self.misc), self.pin["misc_sha256"])

    def test_patch_applies_exactly_and_reproduces_the_candidate(self):
        self.assertEqual(self.applied.returncode, 0, self.applied.stderr)
        self.assertEqual(_sha256(self.patched), self.pin["patched_sha256"])

    def test_patched_middleware_passes_the_contract(self):
        self.assertEqual(self.applied.returncode, 0, self.applied.stderr)
        result = self.contract(self.patched)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_original_middleware_fails_the_contract(self):
        """Negative control: the unpatched release must not pass."""
        result = self.contract(self.original)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("FAILED", result.stderr)


if __name__ == "__main__":
    # Verbose, so a skip names its reason in the suite log.
    unittest.main(verbosity=2)
