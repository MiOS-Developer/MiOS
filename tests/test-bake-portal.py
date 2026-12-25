#!/usr/bin/env python3
# AI-hint: Hermetic positive and negative controls for MP-3 (67-bake-portal.sh): the positive fixture is a REAL stage of the current src/mios-portal (mios-portal-tree stage) packaged like a builder run; phase 67 installs it root-owned/world-readable from the artifact's own install-overlay and proves the result equals the artifact. Negatives: no stage.json, no gzip, a drifted tree, a tampered or missing overlay, a wrong ICO hash, weak provenance (metrics), a tampered tarball, an absent tree, unsafe DEST, and a tampered install caught by verify-install.
# AI-related: automation/67-bake-portal.sh, usr/libexec/mios/mios-portal-tree, usr/libexec/mios/mios-portal-build, etc/fapolicyd/fapolicyd.rules, usr/share/mios/mios.toml
"""Every case runs in a throwaway copy of the repo files the phase needs; the repository is only read."""
import hashlib
import io
import json
import os
import shutil
import stat
import subprocess
import tarfile
import tempfile
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
TREE = "src/mios-portal"
NEEDED = [
    "automation/67-bake-portal.sh",
    "usr/lib/mios/log.sh",
    "usr/lib/mios/mios_toml.py",
    "usr/share/mios/mios.toml",
    "usr/share/mios/reference/alias-derivation.tsv",
    "usr/libexec/mios/mios_cli.py",
    "usr/share/mios/portal/icon-512.png",
    "tools/stage-portal.sh",
    "tools/lib/miosd.sh",
]
TOOL = ["tools/lib/miosd.sh", "mios-portal-tree"]
VERSION = "1.0"   # a stand-in resolved version: only the build copy ever carries one


def setUpModule():
    if subprocess.run([os.path.join(REPO, TOOL[0]), TOOL[1], "--help"], capture_output=True).returncode == 127:
        raise unittest.SkipTest("mios-portal-tree needs miosd: cd src/mios-rs && cargo build -p miosd")


def tearDownModule():
    shutil.rmtree(Fixture.shared or "", ignore_errors=True)


def sha256(path):
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read()).hexdigest()


class Fixture:
    """A repo copy, a real stage of its product tree, and a builder-shaped run directory."""

    shared = None   # one stage, read by every case: a debug build takes seconds to derive the icons

    def __init__(self):
        self.path = tempfile.mkdtemp(prefix="mp3-test-")
        self.root = os.path.join(self.path, "repo")
        for rel in NEEDED:
            dst = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            if os.path.islink(os.path.join(REPO, rel)):   # a tool compiled into miosd
                with open(dst, "w", encoding="utf-8") as fh:
                    fh.write(f'#!/bin/sh\nexec "{REPO}/tools/lib/miosd.sh" "${{0##*/}}" "$@"\n')
                os.chmod(dst, 0o755)
            else:
                shutil.copy2(os.path.join(REPO, rel), dst)
        tdir = "usr/share/mios/theme/templates"
        shutil.copytree(os.path.join(REPO, tdir), os.path.join(self.root, tdir))
        shutil.copytree(os.path.join(REPO, TREE), os.path.join(self.root, TREE))
        os.symlink(os.path.join(REPO, "src/mios-rs"), os.path.join(self.root, "src/mios-rs"))
        self.tool = [os.path.join(self.root, TOOL[0]), TOOL[1]]
        # The installed name is a program, not a Python file, exactly as the link to miosd is.
        installed = os.path.join(self.root, "usr/libexec/mios/mios-portal-tree")
        with open(installed, "w", encoding="utf-8") as fh:
            fh.write('#!/bin/sh\nexec "%s" %s "$@"\n' % tuple(self.tool))
        os.chmod(installed, 0o755)
        # The phase starts the image's installed tool; this box has none, so its copy starts the fixture's.
        phase = os.path.join(self.root, "automation/67-bake-portal.sh")
        with open(phase, encoding="utf-8") as fh:
            text = fh.read()
        with open(phase, "w", encoding="utf-8") as fh:
            fh.write(text.replace("TREE_TOOL=/usr/libexec/mios/mios-portal-tree", f'TREE_TOOL="{installed}"'))
        self.run_dir = os.path.join(self.path, "artifacts/mios-portal/20260101T000000Z")
        self.dest = os.path.join(self.path, "sysroot/usr/lib/mios/portal")
        os.makedirs(self.run_dir)
        if not Fixture.shared:
            shared = tempfile.mkdtemp(prefix="mp3-stage-")
            self.stage_into(os.path.join(shared, "stage"))
            Fixture.shared = shared
        self.stage = os.path.join(Fixture.shared, "stage")
        shutil.copy2(os.path.join(self.stage, "mios-portal-stage.json"), os.path.join(self.run_dir, "stage.json"))
        shutil.copytree(os.path.join(self.stage, "install"), os.path.join(self.run_dir, "install-overlay"))
        self._package()

    def env(self, **extra):
        env = {k: v for k, v in os.environ.items()
               if k not in ("MIOS_TOML", "MIOS_VENDOR_TOML", "MIOS_VENDOR_TOML_D", "DEST", "CTX")
               and not k.startswith("MIOS_DESKTOP_PORTAL_")}
        env.update(MIOS_THEME_ROOT=self.root, MIOS_TOML_ROOT=self.root,
                   MIOS_VENDOR_TOML=os.path.join(self.root, "usr/share/mios/mios.toml"),
                   MIOS_HOST_TOML="/nonexistent.toml", MIOS_USER_TOML="/nonexistent.toml",
                   MIOS_DESKTOP_PORTAL_GECKO_NAME="MiOS Portal", MIOS_DESKTOP_PORTAL_GECKO_BINARY="mios-portal",
                   MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR=self.dest,
                   MIOS_DESKTOP_PORTAL_BUILDER_ARTIFACT_ROOT=os.path.dirname(self.run_dir),
                   MIOS_PORTAL_ARTIFACT_DIR=self.run_dir)
        getter = os.path.join(self.path, "mios-toml-get")
        with open(getter, "w", encoding="utf-8") as fh:
            fh.write(f'#!/bin/sh\nexec "{REPO}/tools/lib/native.sh" mios-toml-get "$@"\n')
        os.chmod(getter, 0o755)
        env.update(MIOS_TOML_GET=getter)
        env.update(extra)
        return env

    def stage_into(self, out):
        versions = os.path.join(self.path, "versions.env")
        with open(versions, "w", encoding="utf-8") as fh:
            fh.write(f"firefox_version={VERSION}\n")
        r = subprocess.run([*self.tool, "stage", "--out", out, "--versions", versions],
                           capture_output=True, text=True, env=self.env(), timeout=180)
        if r.returncode:
            raise RuntimeError(f"stage failed: {r.stdout}\n{r.stderr}")
        return out

    def _package(self, extra=b""):
        """firefox/{firefox,firefox-bin,defaults/pref/channel-prefs.js} plus an 0600 icon, as mach package
        under a 077 umask left them; manifest and metrics as the builder writes them."""
        tar_path = os.path.join(self.run_dir, f"firefox-{VERSION}.en-US.linux-x86_64.tar.xz")
        with tarfile.open(tar_path, "w:xz") as tf:
            def add(name, data, mode):
                ti = tarfile.TarInfo(name)
                ti.size, ti.mode, ti.uid, ti.gid = len(data), mode, 4242, 4242
                tf.addfile(ti, io.BytesIO(data))
            for d in ("firefox", "firefox/defaults", "firefox/defaults/pref", "firefox/browser",
                      "firefox/browser/chrome", "firefox/browser/chrome/icons", "firefox/browser/chrome/icons/default"):
                ti = tarfile.TarInfo(d)
                ti.type, ti.mode = tarfile.DIRTYPE, 0o700
                tf.addfile(ti)
            add("firefox/firefox", b"#!/bin/sh\necho 'mock portal'\n" + extra, 0o755)
            add("firefox/firefox-bin", b"\x7fELF-mock", 0o755)
            add("firefox/defaults/pref/channel-prefs.js", b'pref("app.update.channel", "mios");\n', 0o644)
            add("firefox/browser/chrome/icons/default/default16.png", b"\x89PNG-mock", 0o600)
        manifest = {"package": {"file": os.path.basename(tar_path), "sha256": sha256(tar_path),
                                "executable": "firefox/firefox"},
                    "resolved": {"firefox": VERSION}}
        with open(os.path.join(self.run_dir, "manifest.json"), "w", encoding="utf-8") as fh:
            json.dump(manifest, fh)
        self.metrics({"exit": 0, "product": f"staged:/{TREE}", "smoke": "0"})
        return tar_path

    def metrics(self, data):
        p = os.path.join(self.run_dir, "metrics.json")
        if data is None:
            os.remove(p)
            return
        with open(p, "w", encoding="utf-8") as fh:
            json.dump(data, fh)

    def phase(self, **extra):
        return subprocess.run(["bash", os.path.join(self.root, "automation/67-bake-portal.sh")],
                              env=self.env(**extra), capture_output=True, text=True, timeout=300)

    def verify_install(self):
        return subprocess.run([*self.tool, "verify-install", "--run", self.run_dir,
                               "--dest", self.dest, "--binary", "mios-portal"],
                              env=self.env(), capture_output=True, text=True, timeout=120)

    def close(self):
        shutil.rmtree(self.path, ignore_errors=True)


class TestPortalRepoPreflight(unittest.TestCase):
    def run_preflight(self, code):
        with tempfile.TemporaryDirectory() as tmp:
            mock = os.path.join(tmp, "dnf")
            marker = os.path.join(tmp, "args")
            with open(mock, "w", encoding="utf-8") as script:
                script.write('#!/bin/bash\nprintf "%s\\n" "$@" > "$MARKER"\nexit "$MOCK_RC"\n')
            os.chmod(mock, 0o755)
            env = dict(os.environ, PATH=tmp + os.pathsep + os.environ["PATH"],
                       MARKER=marker, MOCK_RC=str(code))
            result = subprocess.run(
                ["bash", "-ceu", 'source "$1"; mios_ci_require_portal_repo_access',
                 "portal-test", os.path.join(REPO, "tools/lib/ci-runtime.sh")],
                env=env, capture_output=True, text=True, timeout=10)
            with open(marker, encoding="utf-8") as args:
                self.assertEqual(args.read().splitlines(), [
                    "--setopt=timeout=5", "--setopt=retries=1", "--refresh", "makecache"])
            return result

    def test_repo_metadata_success(self):
        result = self.run_preflight(0)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_repo_metadata_failure_is_explicit(self):
        result = self.run_preflight(1)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("private network namespace", result.stderr)
        self.assertIn("host connectivity is not sufficient", result.stderr)

    def test_repo_preflight_precedes_bootstrap_inside_private_producer(self):
        with open(os.path.join(REPO, "tools/lib/ci-runtime.sh"), encoding="utf-8") as src:
            text = src.read()
        self.assertIn("timeout --kill-after=5s 60s dnf", text)
        producer = text.split("mios_ci_build_portal() (", 1)[1].split("mios_ci_verify_devcontainer_account()", 1)[0]
        self.assertLess(producer.index("sudo podman exec"), producer.index("mios_ci_require_portal_repo_access"))
        self.assertLess(producer.index("mios_ci_require_portal_repo_access"),
                        producer.index("dnf install -y --setopt=install_weak_deps=False"))
        self.assertNotIn("--network=host", producer.split("sudo podman exec", 1)[0])


class TestBakePortal(unittest.TestCase):
    def setUp(self):
        self.f = Fixture()

    def tearDown(self):
        self.f.close()

    def ok(self, r):
        self.assertEqual(r.returncode, 0, f"stdout: {r.stdout}\nstderr: {r.stderr}")

    def fails(self, r, needle):
        self.assertNotEqual(r.returncode, 0, f"expected failure ({needle}), got rc 0\n{r.stdout}\n{r.stderr}")
        self.assertIn(needle, r.stdout + r.stderr)
        self.assertFalse(os.path.exists(os.path.join(self.f.dest, "mios-portal")), "a failed phase left an install")

    def stage_run(self, source=None, output=None):
        return subprocess.run(
            [*self.f.tool, "stage-run",
             "--run", source or self.f.run_dir,
             "--out", output or os.path.join(self.f.path, ".staged-portal")],
            env=self.f.env(), capture_output=True, text=True, timeout=180)


    def just_stage(self, recipe="build", explicit=True):
        with open(os.path.join(REPO, "Justfile"), encoding="utf-8") as source:
            text = source.read()
        body = text.split("\n" + recipe + ":", 1)[1].split("\n\n", 1)[0]
        start = body.rindex("\n", 0, body.index("bash tools/stage-portal.sh")) + 1
        end = body.index('    _gh_tok="', start)
        stage = body[start:end].replace("\\\n", "")
        # Success is observed before the recipe-owned EXIT trap removes its
        # own minimal context. No container build is invoked by this fixture.
        stage += ('\ntest -s .staged-portal/manifest.json && '
                  'test ! -e .staged-portal/build.log && '
                  'printf verified > stage-observed\n')
        env = self.f.env()
        if explicit:
            env["MIOS_PORTAL_ARTIFACT_DIR"] = self.f.run_dir
        else:
            env.pop("MIOS_PORTAL_ARTIFACT_DIR", None)
            getter = os.path.join(self.f.root, "usr/libexec/mios/mios-toml-get")
            with open(getter, "w", encoding="utf-8") as fh:
                fh.write('#!/bin/sh\n[ "$*" = "desktop.portal.builder artifact_root" ] || exit 2\n'
                         'printf "%s\\n" ' + __import__("shlex").quote(os.path.dirname(self.f.run_dir)) + '\n')
            os.chmod(getter, 0o700)
        return subprocess.run(["bash", "-eu", "-c", stage], cwd=self.f.root, env=env,
                              text=True, capture_output=True, timeout=120)

    def test_just_recipes_stage_verified_explicit_run_and_clean_only_their_context(self):
        for recipe in ("build", "build-logged", "build-verbose"):
            with self.subTest(recipe=recipe):
                result = self.just_stage(recipe)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(os.path.isfile(os.path.join(self.f.root, "stage-observed")))
                self.assertFalse(os.path.lexists(os.path.join(self.f.root, ".staged-portal")))

    def test_just_stage_resolves_artifact_root_from_ssot(self):
        result = self.just_stage(explicit=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.isfile(os.path.join(self.f.root, "stage-observed")))

    def test_a_machine_without_a_portal_build_makes_one(self):
        """A fresh clone stopped here: the Portal browser is no part of git and was only built by hand."""
        library = os.path.join(self.f.root, "tools/lib/ci-runtime.sh")
        with open(library, "w", encoding="utf-8") as fh:
            fh.write('mios_ci_build_portal() { mkdir "$1/.staged-portal"; echo built > "$1/.staged-portal/manifest.json"; }\n')
        with open(os.path.join(self.f.root, "tools/ci-suites.py"), "w", encoding="utf-8") as fh:
            fh.write('print("registry.example/builder:1")\n')
        tools = os.path.join(self.f.path, "bin")
        os.makedirs(tools)
        # sudo runs rm as itself and answers every podman call; no container starts here.
        with open(os.path.join(tools, "sudo"), "w", encoding="utf-8") as fh:
            fh.write('#!/bin/sh\n[ "$1" = podman ] || exec "$@"\n')
        os.chmod(os.path.join(tools, "sudo"), 0o755)
        with open(os.path.join(self.f.run_dir, "install-overlay", "policies.json"), "a", encoding="utf-8") as fh:
            fh.write("built from another source")
        os.environ["PATH"], path = tools + os.pathsep + os.environ["PATH"], os.environ["PATH"]
        try:
            result = self.just_stage(explicit=False)
        finally:
            os.environ["PATH"] = path
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("building it now", result.stderr)

    def test_just_stage_rejects_tampering_before_container_work(self):
        with open(os.path.join(self.f.run_dir, "manifest.json"), encoding="utf-8") as fh:
            package = json.load(fh)["package"]["file"]
        with open(os.path.join(self.f.run_dir, package), "ab") as fh:
            fh.write(b"tampered")
        for recipe in ("build", "build-logged", "build-verbose"):
            result = self.just_stage(recipe)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("sha256 mismatch", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(self.f.root, "stage-observed")))
            self.assertFalse(os.path.lexists(os.path.join(self.f.root, ".staged-portal")))

    def test_just_stage_preserves_a_preexisting_context(self):
        target = os.path.join(self.f.root, ".staged-portal")
        os.mkdir(target)
        canary = os.path.join(target, "operator-owned")
        with open(canary, "w", encoding="utf-8") as fh:
            fh.write("preserved")
        result = self.just_stage()
        self.assertNotEqual(result.returncode, 0)
        with open(canary, encoding="utf-8") as fh:
            self.assertEqual(fh.read(), "preserved")
        self.assertFalse(os.path.exists(os.path.join(self.f.root, "stage-observed")))

    def test_image_consumer_provisions_the_verifiers_programs(self):
        # Containerfile installs self-build before phase 67 verifies its artifact.
        with open(os.path.join(REPO, "usr/share/mios/mios.toml"), "rb") as fh:
            data = tomllib.load(fh)
        self.assertLessEqual({"gzip", "xz"}, set(data["packages"]["self-build"]["pkgs"]))

    def test_ci_context_exports_only_verified_deliverable(self):
        with open(os.path.join(self.f.run_dir, "build.log"), "w") as fh:
            fh.write("unrelated build log")
        result = self.stage_run()
        self.ok(result)
        output = os.path.join(self.f.path, ".staged-portal")
        with open(os.path.join(output, "manifest.json")) as fh:
            manifest = json.load(fh)
        self.assertEqual(set(os.listdir(output)), {
            "manifest.json", "metrics.json", "stage.json", "install-overlay",
            manifest["package"]["file"]})
        self.assertEqual(sha256(os.path.join(output, manifest["package"]["file"])),
                         manifest["package"]["sha256"])
        self.ok(subprocess.run(
            [*self.f.tool, "verify-run", "--run", output],
            env=self.f.env(), capture_output=True, text=True, timeout=180))

    def image_context(self, plan, run=None):
        path = os.path.join(self.f.path, "phase-list")
        with open(path, "w", encoding="utf-8") as out:
            out.write(plan)
        return subprocess.run(
            [*self.f.tool, "verify-image-context",
             "--run", run or self.f.run_dir, "--phase-list", path],
            env=self.f.env(), capture_output=True, text=True, timeout=180)

    def test_image_context_full_rejects_tarball_only_before_system_bake(self):
        incomplete = os.path.join(self.f.path, "tarball-only")
        os.mkdir(incomplete)
        with open(os.path.join(self.f.run_dir, "manifest.json"), encoding="utf-8") as fh:
            package = json.load(fh)["package"]["file"]
        shutil.copyfile(os.path.join(self.f.run_dir, package), os.path.join(incomplete, package))
        result = self.image_context("66-bake-quickshell.sh:true\n67-bake-portal.sh:true\n", incomplete)
        self.fails(result, "invalid Portal artifact")
        self.assertIn("manifest.json", result.stderr)
        self.assertEqual(os.listdir(incomplete), [package])

    def test_image_context_selected_profile_requires_current_tree(self):
        plan = "67-bake-portal.sh:true\n"
        result = self.image_context(plan)
        self.ok(result)
        self.assertIn("verified before system bake", result.stdout)
        with open(os.path.join(self.f.run_dir, "install-overlay", "policies.json"), "a") as fh:
            fh.write("drift")
        self.fails(self.image_context(plan), "difference(s)")

    def test_image_context_profile_without_portal_accepts_empty_context(self):
        empty = os.path.join(self.f.path, "empty-context")
        os.mkdir(empty)
        for plan in ("01-system-files-overlay.sh:true\n",
                     "01-system-files-overlay.sh:true\n59-tools.sh:true\n"):
            with self.subTest(plan=plan):
                result = self.image_context(plan, empty)
                self.ok(result)
                self.assertIn("outside the selected profile", result.stdout)
                self.assertEqual(os.listdir(empty), [])

    def test_image_context_refuses_invalid_or_empty_native_phase_plan(self):
        for plan in ("", "not-a-phase\n", "67-bake-portal.sh:maybe\n",
                     "59-tools.sh:true\n59-tools.sh:true\n"):
            with self.subTest(plan=plan):
                result = self.image_context(plan)
                self.fails(result, "native build phase plan")

    def test_image_context_gate_precedes_the_system_build(self):
        with open(os.path.join(REPO, "Containerfile"), encoding="utf-8") as fh:
            text = fh.read()
        after_deps = text.index("install_packages_strict self-build;")
        gate = text.index("mios-portal-tree verify-image-context", after_deps)
        self.assertLess(gate, text.index("55-native-build.sh --toolchain", after_deps))
        self.assertLess(gate, text.index("automation/build.sh", gate))
        self.assertIn("miosd build --list --profile", text[after_deps:gate])
        self.assertIn("miosd build --list >", text[after_deps:gate])
        self.assertIn("--run /ctx/artifacts/portal", text[gate:gate + 220])

    def test_ci_context_missing_artifact_fails_without_placeholder(self):
        empty = os.path.join(self.f.path, "empty")
        os.mkdir(empty)
        self.fails(self.stage_run(source=empty), "invalid Portal artifact")
        self.assertFalse(os.path.exists(os.path.join(self.f.path, ".staged-portal")))

    def test_ci_context_requires_completed_staged_smoke(self):
        for metrics in (
            {"exit": 1, "product": "staged:/src/mios-portal", "smoke": "0"},
            {"exit": 0, "product": "placeholder", "smoke": "0"},
            {"exit": 0, "product": "staged:/src/mios-portal", "smoke": "skipped"},
        ):
            with self.subTest(metrics=metrics):
                self.f.metrics(metrics)
                self.fails(self.stage_run(), "builder metrics require")
                self.assertFalse(os.path.exists(os.path.join(self.f.path, ".staged-portal")))

    def test_ci_context_rejects_tampered_package(self):
        with open(os.path.join(self.f.run_dir, "manifest.json")) as fh:
            manifest = json.load(fh)
        with open(os.path.join(self.f.run_dir, manifest["package"]["file"]), "ab") as fh:
            fh.write(b"tampered")
        self.fails(self.stage_run(), "sha256 mismatch")

    def test_ci_context_rejects_external_package_symlink(self):
        with open(os.path.join(self.f.run_dir, "manifest.json")) as fh:
            manifest = json.load(fh)
        package = os.path.join(self.f.run_dir, manifest["package"]["file"])
        external = os.path.join(self.f.path, "external-package")
        shutil.move(package, external)
        os.symlink(external, package)
        self.fails(self.stage_run(), "regular artifact file")

    def test_ci_context_rejects_package_path_traversal(self):
        path = os.path.join(self.f.run_dir, "manifest.json")
        with open(path) as fh:
            manifest = json.load(fh)
        manifest["package"]["file"] = "../outside.tar.xz"
        with open(path, "w") as fh:
            json.dump(manifest, fh)
        self.fails(self.stage_run(), "incomplete or unsafe")

    def test_ci_context_rechecks_current_source_overlay(self):
        path = os.path.join(self.f.run_dir, "install-overlay", "policies.json")
        with open(path, "a") as fh:
            fh.write("tampered")
        self.fails(self.stage_run(), "difference(s)")
        self.assertFalse(os.path.exists(os.path.join(self.f.path, ".staged-portal")))

    def test_ci_context_preserves_existing_output(self):
        output = os.path.join(self.f.path, ".staged-portal")
        os.mkdir(output)
        marker = os.path.join(output, "owner")
        with open(marker, "w") as fh:
            fh.write("preserve")
        self.fails(self.stage_run(), "output already exists")
        with open(marker) as fh:
            self.assertEqual(fh.read(), "preserve")

    # ------------------------------------------------------------- positive controls
    def test_positive_installs_the_artifact_and_proves_it(self):
        r = self.f.phase()
        self.ok(r)
        self.assertIn("verify-stage:", r.stdout + r.stderr)
        self.assertIn("verify-install:", r.stdout + r.stderr)
        d = self.f.dest
        self.assertEqual(os.readlink(os.path.join(d, "mios-portal")), "firefox")
        self.assertTrue(os.access(os.path.join(d, "mios-portal"), os.X_OK))
        # The overlay is the artifact's (== staged install/), laid at the same relative paths.
        for rel in ("browser/defaults/preferences/mios-portal.js", "distribution/policies.json", "mios-autoconfig.cfg"):
            self.assertEqual(sha256(os.path.join(d, rel)), sha256(os.path.join(self.f.run_dir, "install-overlay", rel)), rel)
        self.assertFalse(os.path.exists(os.path.join(d, "defaults/pref/mios-portal.js")),
                         "prefs must be app-level (browser/defaults/preferences), not GRE defaults/pref")
        # The 0600 icon and 0700 dirs of the package come out world-readable, nothing group/other-writable.
        for dp, ds, fs in os.walk(d):
            for x in ds + fs:
                st = os.lstat(os.path.join(dp, x))
                if stat.S_ISLNK(st.st_mode):
                    continue
                self.assertTrue(st.st_mode & 0o004, f"{x} not world-readable: {oct(st.st_mode)}")
                self.assertFalse(st.st_mode & 0o022, f"{x} group/other-writable: {oct(st.st_mode)}")
        self.ok(self.f.verify_install())
        self.assertEqual([n for n in os.listdir(os.path.dirname(d)) if n.startswith(".portal.")], [],
                         "staging/rollback directories were left behind")

    def test_positive_reinstall_replaces_the_previous_tree(self):
        self.ok(self.f.phase())
        with open(os.path.join(self.f.dest, "stray-hand-copied-file"), "w") as fh:
            fh.write("x")
        self.ok(self.f.phase())
        self.assertFalse(os.path.exists(os.path.join(self.f.dest, "stray-hand-copied-file")))

    def test_live_rerun_keeps_an_identical_browser_in_place(self):
        """Replacing the tree under an open browser makes it ask for a restart."""
        self.ok(self.f.phase())
        before = os.stat(self.f.dest).st_ino
        self.ok(self.f.phase(MIOS_LIVE_APPLY="1"))
        self.assertEqual(os.stat(self.f.dest).st_ino, before)
        with open(os.path.join(self.f.dest, "mios-autoconfig.cfg"), "a") as fh:
            fh.write("x")
        self.ok(self.f.phase(MIOS_LIVE_APPLY="1"))
        self.assertNotEqual(os.stat(self.f.dest).st_ino, before)

    def test_positive_icon_derivation_is_deterministic(self):
        again = self.f.stage_into(os.path.join(self.f.path, "stage2"))
        bdir = "configs/branding/mios"
        names = sorted(os.listdir(os.path.join(self.f.stage, bdir)))
        self.assertIn("firefox.ico", names)
        self.assertIn("firefox64.ico", names)
        for n in names:
            p1, p2 = os.path.join(self.f.stage, bdir, n), os.path.join(again, bdir, n)
            if os.path.isfile(p1):
                self.assertEqual(sha256(p1), sha256(p2), n)

    # ------------------------------------------------------------- negative controls: stage
    def test_negative_no_stage_json_fails(self):
        os.remove(os.path.join(self.f.run_dir, "stage.json"))
        self.fails(self.f.phase(), "stage.json must be a regular artifact file")

    def test_negative_no_gzip_fails(self):
        shim = os.path.join(self.f.path, "shim")
        os.makedirs(shim)
        for name in os.listdir("/usr/bin"):
            if name != "gzip":
                os.symlink(os.path.join("/usr/bin", name), os.path.join(shim, name))
        self.fails(self.f.phase(PATH=shim), "gzip is required")

    def test_negative_tree_drift_after_the_build_fails(self):
        p = os.path.join(self.f.root, TREE, "install/mios-autoconfig.cfg")
        with open(p, "a", encoding="utf-8") as fh:
            fh.write("// edited on the host after the build\n")
        r = self.f.phase()
        self.fails(r, "Artifact check failed")
        self.assertIn("install/mios-autoconfig.cfg", r.stderr)

    def test_negative_file_added_to_the_tree_fails(self):
        with open(os.path.join(self.f.root, TREE, "install/distribution/extra.json"), "w") as fh:
            fh.write("{}")
        self.fails(self.f.phase(), "absent from the artifact's stage")

    def test_negative_wrong_ico_hash_fails(self):
        p = os.path.join(self.f.run_dir, "stage.json")
        with open(p, encoding="utf-8") as fh:
            st = json.load(fh)
        st["files"]["configs/branding/mios/firefox.ico"] = "0" * 64
        with open(p, "w", encoding="utf-8") as fh:
            json.dump(st, fh)
        r = self.f.phase()
        self.fails(r, "Artifact check failed")
        self.assertIn("configs/branding/mios/firefox.ico", r.stderr)

    def test_negative_overlay_tampered_fails(self):
        with open(os.path.join(self.f.run_dir, "install-overlay/mios-autoconfig.cfg"), "a") as fh:
            fh.write("// tampered\n")
        self.fails(self.f.phase(), "is not the staged")

    def test_negative_overlay_missing_fails(self):
        shutil.rmtree(os.path.join(self.f.run_dir, "install-overlay"))
        self.fails(self.f.phase(), "install-overlay must be an artifact directory")

    def test_negative_tree_absent_fails(self):
        shutil.rmtree(os.path.join(self.f.root, TREE))
        self.fails(self.f.phase(), "Artifact check failed")

    # ------------------------------------------------------------- negative controls: provenance
    def test_negative_metrics_missing_fails(self):
        self.f.metrics(None)
        self.fails(self.f.phase(), "metrics.json: ")

    def test_negative_override_product_fails(self):
        self.f.metrics({"exit": 0, "product": "override:/tmp/x", "smoke": "0"})
        self.fails(self.f.phase(), "a staged product")

    def test_negative_failed_or_skipped_smoke_fails(self):
        for smoke in ("1", "skipped"):
            self.f.metrics({"exit": 0, "product": f"staged:/{TREE}", "smoke": smoke})
            self.fails(self.f.phase(), "smoke 0")

    def test_negative_failed_build_fails(self):
        self.f.metrics({"exit": 2, "product": f"staged:/{TREE}", "smoke": "0"})
        self.fails(self.f.phase(), "require exit 0")

    def test_negative_tampered_tarball_fails(self):
        with open(os.path.join(self.f.run_dir, f"firefox-{VERSION}.en-US.linux-x86_64.tar.xz"), "ab") as fh:
            fh.write(b"\x00corrupt")
        self.fails(self.f.phase(), "sha256 mismatch")

    def test_negative_missing_artifact_fails_fatally(self):
        empty = os.path.join(self.f.path, "empty")
        os.makedirs(empty)
        self.fails(self.f.phase(MIOS_PORTAL_ARTIFACT_DIR=empty, MIOS_DESKTOP_PORTAL_BUILDER_ARTIFACT_ROOT=empty), "fatal=true")

    # ------------------------------------------------------------- negative controls: install proof and guards
    def test_negative_verify_install_catches_a_tampered_install(self):
        self.ok(self.f.phase())
        self.ok(self.f.verify_install())
        with open(os.path.join(self.f.dest, "mios-autoconfig.cfg"), "a") as fh:
            fh.write("// hand-copied\n")
        r = self.f.verify_install()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-autoconfig.cfg", r.stderr)
        self.ok(self.f.phase())
        with open(os.path.join(self.f.dest, "extra.js"), "w") as fh:
            fh.write("x")
        r = self.f.verify_install()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("extra.js: installed but not part of the artifact", r.stderr)

    def test_negative_unsafe_dest_refuses(self):
        self.assertIn("protected system directory", self.f.phase(MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR="/usr").stderr)
        self.assertIn("is not [desktop.portal.gecko].install_dir", self.f.phase(DEST=os.path.join(self.f.path, "elsewhere")).stderr)

    def test_negative_empty_dest_fails_fatally(self):
        for extra in ({"DEST": ""}, {"MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR": ""}):
            r = self.f.phase(**extra)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("DEST is empty", r.stderr)

    def test_fapolicyd_rules_retargeted(self):
        with open(os.path.join(REPO, "etc/fapolicyd/fapolicyd.rules"), encoding="utf-8") as fh:
            content = fh.read()
        self.assertIn("dir=/usr/lib/mios/portal/", content)
        self.assertNotIn("dir=/usr/lib/mios/webshell/", content)


if __name__ == "__main__":
    unittest.main()
