#!/usr/bin/env python3
# AI-hint: Runs the Open WebUI preload-context contract against modules read out of the SSOT's latest upstream image: the patched middleware must pass it and the original must fail it.
# AI-related: tests/fixtures/owui/preload-context-contract.py, usr/share/mios/open-webui/patches/preload-context.patch, usr/share/mios/mios.toml [owui.preload_context], usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py
# AI-doc: usr/share/doc/mios/owui-preload-context.md
"""The preload-context patch, proven on the latest upstream Open WebUI MiOS runs.

MiOS tracks the latest upstream release, so nothing here freezes one: the image is the
one the SSOT runs ([owui.preload_context].image_key names [image.sidecars].open_webui,
the floating :main), and the hashes are those of the modules this run actually read.

The contract (tests/fixtures/owui/preload-context-contract.py) needs three modules: the
upstream middleware with the patch applied, the upstream misc helpers, and this tree's
gateway repair. The upstream two are not vendored. They are read out of the newest local
copy of that image through a throwaway `podman run` with no pull and no network.

Pulling is opt-in: with MIOS_TEST_PULL_LATEST=1 the suite pulls the image first. Without
it, a host whose container storage lacks the image (an offline CI) skips with that
reason, as the repo's other suites skip when the host lacks what they exercise.
MIOS_TEST_PODMAN_BIN selects the podman binary.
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
    """[owui.preload_context] with `image` resolved from the SSOT key it names."""
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
        ssot = tomllib.load(fh)
    pin = dict(ssot["owui"]["preload_context"])
    value = ssot
    for part in pin["image_key"].split("."):
        value = value[part]
    if not isinstance(value, str) or "@sha256:" in value or not value.strip():
        raise AssertionError(f"[{pin['image_key']}] must name the floating upstream image, got {value!r}")
    pin["image"] = value
    return pin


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


class PreloadContextOnTheLatestRelease(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pin = _pin()
        podman = _podman()
        if podman is None:
            raise unittest.SkipTest("not runnable here: no usable podman (MIOS_TEST_PODMAN_BIN or PATH)")
        if os.environ.get("MIOS_TEST_PULL_LATEST") == "1":
            pulled = subprocess.run([podman, "pull", cls.pin["image"]],
                                    capture_output=True, text=True, timeout=3600)
            if pulled.returncode != 0:
                raise AssertionError(f"MIOS_TEST_PULL_LATEST=1 but {cls.pin['image']} did not pull: "
                                     + pulled.stderr.strip()[-400:])
        # The floating tag resolves to the newest local copy of the image.
        probe = subprocess.run([podman, "image", "inspect", "--format", "{{.Id}}", cls.pin["image"]],
                               capture_output=True, text=True, timeout=120)
        if probe.returncode != 0:
            raise unittest.SkipTest(f"not runnable here: {cls.pin['image']} is not in local container "
                                    "storage (MIOS_TEST_PULL_LATEST=1 pulls it first)")
        cls.image_id = probe.stdout.strip()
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

    def test_image_modules_are_what_this_run_read(self):
        # The hashes track the image read, not a frozen release; they are named in the log.
        for module in (self.original, self.misc):
            self.assertTrue(module.read_bytes().strip(), f"{module.name} read empty from {self.pin['image']}")
            compile(module.read_bytes(), str(module), "exec")
        print(f"\n[owui-preload] {self.pin['image']} id {self.image_id}: middleware sha256 "
              f"{_sha256(self.original)}, misc sha256 {_sha256(self.misc)}", file=sys.stderr)

    def test_patch_applies_exactly_and_changes_the_module(self):
        self.assertEqual(self.applied.returncode, 0, self.applied.stderr)
        self.assertNotEqual(_sha256(self.patched), _sha256(self.original))
        print(f"\n[owui-preload] patched middleware sha256 {_sha256(self.patched)}", file=sys.stderr)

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
