#!/usr/bin/env python3
# AI-hint: Two-sided tests for the cloud/container overlay: bootstrap.sh renders [deployment.cloud.overlay] as a host drop-in, the resolver merges it, and the first-boot model pullers and flatpak installer then do nothing; without it they run as before. gce-up's Fedora CoreOS node: its Ignition config bootc-switches the VM to [image].ref.
# AI-related: .devcontainer/cloud-shell/bootstrap.sh, usr/share/mios/mios.toml, usr/libexec/mios/mios-ai-firstboot, usr/libexec/mios/mios-models-firstboot, usr/libexec/mios/mios-bound-images-firstboot, usr/libexec/mios-flatpak-install
# AI-functions: TestOverlayRender, TestFirstbootPulls, TestFlatpakInstall, TestCloudScripts, TestSshCert, TestGceNode
# The preflight's choice between [image].ref and [image].core_ref is two-sided here: planted free-space
# thresholds pick the full image, the core image, or fail naming both; `status` names the chosen one.
"""Each consumer runs from a copy whose absolute state paths point into a temp
dir, with network and package tools replaced by stubs that log their calls. The
SSOT values come from the real resolver (usr/libexec/mios/mios-toml-get) reading
the checkout's vendor mios.toml plus a host drop-in dir, so the chain under test
is the one a cloud deployment runs: render -> drop-in -> merge -> gate."""

import os
import hashlib
import json
import re
import runpy
import shutil
import shlex
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path
from unittest import mock

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
BOOTSTRAP = os.path.join(ROOT, ".devcontainer/cloud-shell/bootstrap.sh")
MIOSD = os.path.join(ROOT, "tools/lib/miosd.sh")
TOML_GET = os.path.join(ROOT, "usr/libexec/mios/mios-toml-get")
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")

STUB = '#!/bin/sh\nprintf "%s %s\\n" "$(basename "$0")" "$*" >> "$STUB_LOG"\n'

MODEL_REPO = "example/repo"
MODEL_FILE = "t.gguf"
MODEL_COMMIT = "0123456789abcdef0123456789abcdef01234567"
FAKE_CURL = r"""#!/usr/bin/env python3
import os, shutil, shlex, sys
args = sys.argv[1:]
with open(os.environ["STUB_LOG"], "a") as log:
    log.write("curl " + shlex.join(args) + "\n")
url = next(arg for arg in args if arg.startswith(("https://", "http://")))
source = os.path.join(os.environ["FIXTURE_HTTP"], url.split("://", 1)[1].replace("?", "__Q__"))
if not os.path.isfile(source):
    sys.exit(22)
if "-o" in args:
    shutil.copyfile(source, args[args.index("-o") + 1])
else:
    sys.stdout.write(open(source).read())
"""


FAKE_PODMAN = r"""#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
with open(os.environ["STUB_LOG"], "a") as log:
    log.write("podman " + " ".join(args) + "\n")
while args and args[0] in ("--root", "--runroot"):
    args = args[2:]
state = pathlib.Path(os.environ["FIXTURE_OCI"])
policy = json.loads((state / "policy.json").read_text()) if (state / "policy.json").exists() else {}
cache = set(json.loads((state / "cache.json").read_text())) if (state / "cache.json").exists() else set()
if args[:2] == ["image", "exists"]:
    sys.exit(0 if args[2] in cache else 1)
if args and args[0] == "pull":
    name = args[1]
    if name in policy.get("fail", []):
        print("private OCI transport unavailable for " + name, file=sys.stderr)
        sys.exit(125)
    if name not in policy.get("missing_after_pull", []):
        cache.add(name)
        (state / "cache.json").write_text(json.dumps(sorted(cache)))
sys.exit(0)
"""



def _write(path, text, mode=0o644):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)
    os.chmod(path, mode)


def render_overlay():
    r = subprocess.run(["bash", BOOTSTRAP, "overlay"], capture_output=True, text=True)
    if r.returncode != 0:
        raise AssertionError(f"bootstrap.sh overlay failed: {r.stderr}")
    return r.stdout


@unittest.skipIf(os.name == "nt", "the consumers are POSIX shell and Linux paths")
class Harness(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="cloud-overlay-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.bin = os.path.join(self.tmp, "bin")
        self.log = os.path.join(self.tmp, "calls.log")
        self.dropins = os.path.join(self.tmp, "etc/mios/mios.d")
        self.fixture_root = os.path.join(self.tmp, "root")
        self.state = os.path.join(self.tmp, "var")
        self.models = os.path.join(self.tmp, "models")
        os.makedirs(self.state)
        resolver = os.path.join(self.fixture_root, "usr/lib/mios/mios_toml.py")
        os.makedirs(os.path.dirname(resolver), exist_ok=True)
        shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_toml.py"), resolver)
        self.http = os.path.join(self.tmp, "http")
        self.payload = b"GGUF" + bytes(range(64))
        self.digest = hashlib.sha256(self.payload).hexdigest()
        self.serve_model()

        os.makedirs(self.dropins)
        open(self.log, "w").close()
        for name in ("flatpak", "systemctl", "loginctl", "logger", "sudo", "dnf", "git"):
            self.stub(name)
        # Replace only the transport. The real provisioner hashes these bytes.
        _write(os.path.join(self.bin, "curl"), FAKE_CURL, 0o755)
        self.oci = os.path.join(self.tmp, "oci")
        os.makedirs(self.oci)
        _write(os.path.join(self.bin, "podman"), FAKE_PODMAN, 0o755)
        self.stub("systemd-detect-virt", 'echo none\n')
        self.stub("id", 'exit 1\n')
        # The real resolver, confined to the checkout's vendor SSOT and this test's host drop-ins.
        self.toml_get = os.path.join(self.tmp, "mios-toml-get")
        _write(self.toml_get, f'#!/bin/sh\nexec {shlex.quote(TOML_GET)} "$@"\n', 0o755)

    def serve_model(self, payload=None, published_digest=None):
        payload = self.payload if payload is None else payload
        digest = self.digest if published_digest is None else published_digest
        api = os.path.join(self.http, f"huggingface.co/api/models/{MODEL_REPO}/revision/main__Q__blobs=true")
        _write(api, json.dumps({"sha": MODEL_COMMIT, "siblings": [
            {"rfilename": MODEL_FILE, "lfs": {"sha256": digest, "size": len(payload)}}]}))
        blob = os.path.join(self.http, f"huggingface.co/{MODEL_REPO}/resolve/{MODEL_COMMIT}/{MODEL_FILE}")
        os.makedirs(os.path.dirname(blob), exist_ok=True)
        with open(blob, "wb") as f:
            f.write(payload)

    def configure_models(self):
        _write(os.path.join(self.dropins, "10-fixture-models.toml"),
               "[llamacpp]\nmodels_dir = " + json.dumps(self.models) + "\n"
               + f'bake_models = "{MODEL_FILE}={MODEL_REPO}:{MODEL_FILE}"\n'
               + '[ai]\nfirstboot_models = [\n'
               + f'  {{name = "{MODEL_FILE}", source = "https://huggingface.co/{MODEL_REPO}/resolve/main/{MODEL_FILE}"}}\n'
               + ']\n')

    def assert_verified_model(self):
        path = os.path.join(self.models, MODEL_FILE)
        with open(path, "rb") as f:
            self.assertEqual(hashlib.sha256(f.read()).hexdigest(), self.digest)
        with open(os.path.join(self.models, "models.tsv")) as f:
            row = f.read().splitlines()[1].split("\t")
        self.assertEqual(row[:4], [MODEL_FILE,
            f"https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_COMMIT}/{MODEL_FILE}",
            MODEL_COMMIT, self.digest])
        self.assertTrue(os.path.isfile(os.path.join(self.models, ".ready")))
        self.assertTrue(os.path.isfile(os.path.join(self.state, ".models-firstboot-done-v2")))

    def stub(self, name, body=""):
        _write(os.path.join(self.bin, name), STUB + body, 0o755)

    def tool_ran(self, r):
        """`r`, unless the wrapper found no miosd to run the compiled tools."""
        if "needs miosd:" in r.stderr:
            self.skipTest("miosd is not built: cd src/mios-rs && cargo build -p miosd")
        return r

    def env(self, **extra):
        e = {k: v for k, v in os.environ.items() if k == "MIOS_MIOSD_BIN" or not k.startswith("MIOS_")}
        e.update(PATH=self.bin + os.pathsep + os.environ["PATH"], STUB_LOG=self.log,
                 FIXTURE_HTTP=self.http, FIXTURE_OCI=self.oci, MIOS_HF_ENDPOINT="https://huggingface.co",
                 MIOS_TOML_GET=self.toml_get, MIOS_VENDOR_TOML=extra.pop("vendor", SSOT),
                 MIOS_TOML_ROOT=self.fixture_root, MIOS_VENDOR_TOML_D=os.path.join(self.tmp, "none.d"),
                 MIOS_HOST_TOML=os.path.join(self.tmp, "etc/mios/mios.toml"), MIOS_HOST_TOML_D=self.dropins,
                 MIOS_USER_TOML=os.path.join(self.tmp, "user/mios.toml"),
                 MIOS_USER_TOML_D=os.path.join(self.tmp, "user/mios.d"),
                 MIOS_MODELS_DIR=os.path.join(self.state, "llamacpp/models"),
                 MIOS_MODELS_STATE_DIR=self.state, MIOS_BOUND_IMAGES_STATE_DIR=self.state)
        e.update(extra)
        return e

    def apply_overlay(self):
        _write(os.path.join(self.dropins, "50-cloud.toml"), render_overlay())

    def calls(self):
        with open(self.log, encoding="utf-8") as fh:
            return fh.read()

    def copy(self, rel, rewrites):
        with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
            text = fh.read()
        for old, new in rewrites:
            self.assertIn(old, text, f"{rel} no longer holds {old}; update this fixture")
            text = text.replace(old, new)
        dst = os.path.join(self.fixture_root, rel)
        _write(dst, text, 0o755)
        return dst

    def get(self, *key):
        r = subprocess.run([self.toml_get, *key], capture_output=True, text=True, env=self.env())
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.strip()


class TestOverlayRender(Harness):
    def test_overlay_is_the_ssot_table(self):
        with open(SSOT, "rb") as fh:
            want = tomllib.load(fh)["deployment"]["cloud"]["overlay"]
        self.assertEqual(want, tomllib.loads(render_overlay()))
        for table in ("ai", "desktop", "blade", "tailscale"):
            self.assertIn(table, want, f"[deployment.cloud.overlay.{table}] is gone")

    def test_resolver_merges_the_dropin_both_ways(self):
        self.assertEqual("true", self.get("ai", "firstboot_pulls", "x"))
        self.assertEqual("true", self.get("desktop", "runtime_installs", "x"))
        self.assertEqual("hybrid", self.get("blade", "type", "x"))
        self.assertEqual("kernel", self.get("tailscale", "mode", "x"))
        self.assertEqual("true", self.get("tailscale", "advertise_exit_node", "x"))
        self.assertEqual("", self.get("tailscale", "socks5_server", "x"))
        self.apply_overlay()
        self.assertEqual("false", self.get("ai", "firstboot_pulls", "x"))
        self.assertEqual("false", self.get("desktop", "runtime_installs", "x"))
        self.assertEqual("headless", self.get("blade", "type", "x"))
        self.assertEqual("userspace", self.get("tailscale", "mode", "x"))
        self.assertEqual("true", self.get("tailscale", "advertise_exit_node", "x"))
        self.assertEqual("true", self.get("tailscale", "shields_up", "x"))
        self.assertEqual("127.0.0.1:1055", self.get("tailscale", "socks5_server", "x"))


class TestFirstbootPulls(Harness):
    def ai_firstboot(self, engine=None):
        self.configure_models()
        if engine is not None:
            # Whether a safetensors snapshot is pulled follows [ai].heavy_engine, so a case
            # that depends on it names the engine instead of inheriting the vendor's.
            _write(os.path.join(self.dropins, "20-fixture-heavy-engine.toml"),
                   f'[ai]\nheavy_engine = "{engine}"\n')
        fetcher = os.path.join(self.tmp, "mios-models-firstboot")
        _write(fetcher, f'#!/bin/sh\nexec {shlex.quote(MIOSD)} mios-models-firstboot\n', 0o755)
        venv = os.path.join(self.tmp, "venv")
        _write(os.path.join(venv, "bin/hermes"), "#!/bin/sh\n", 0o755)
        _write(os.path.join(venv, "bin/python3"), STUB.replace("$(basename \"$0\")", "venv-python3"), 0o755)
        fb = os.path.join(self.tmp, "firstboot.list")
        _write(fb, "docker.io/example/inference:latest\nlocalhost/mios-fixture:latest\n")
        script = self.copy("usr/libexec/mios/mios-ai-firstboot", [
            ("/etc/mios/install.env", os.path.join(self.tmp, "none.env")),
            ("/usr/libexec/mios/mios-models-firstboot", fetcher),
            ("/usr/lib/mios/agents/.venv", venv),
            ("/usr/share/mios/llamacpp/models", os.path.join(self.tmp, "models")),
            ("/usr/share/mios/vllm/model", os.path.join(self.tmp, "vllm")),
            ("/usr/lib/mios/bake/plan.d/firstboot.list", fb),
            ("/usr/libexec/mios/seed-db-config.py", os.path.join(self.tmp, "none.py")),
            ("/var/lib/mios", os.path.join(self.tmp, "var")),
        ])
        env = self.env(MIOS_SGLANG_BAKE_MODEL="example/model", MIOS_PG_WAIT_RETRIES="0")
        return self.tool_ran(subprocess.run(["bash", script], capture_output=True, text=True, env=env, timeout=120))

    def test_without_overlay_ai_firstboot_pulls(self):
        r = self.ai_firstboot(engine="vllm")
        calls = self.calls()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn(f"/api/models/{MODEL_REPO}/revision/main", calls, r.stdout + r.stderr)
        self.assertIn(f"/resolve/{MODEL_COMMIT}/{MODEL_FILE}", calls)
        self.assert_verified_model()
        self.assertIn("venv-python3 - example/model", calls)
        self.assertIn("pull docker.io/example/inference:latest", calls)
        self.assertNotIn("pull localhost/", calls)
        self.assertNotIn("No module named", r.stderr)
        self.assertFalse(os.path.exists(os.path.join(self.state, ".ai-firstboot-done")),
                         "the stubbed unavailable database must not retire firstboot")

    def assert_ggufs_without_a_snapshot(self, engine):
        # A GGUF engine serves the verified local fleet: the GGUFs and bound images still
        # come down, the stale safetensors repository in MIOS_SGLANG_BAKE_MODEL never does.
        r = self.ai_firstboot(engine=engine)
        calls = self.calls()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn(f"/api/models/{MODEL_REPO}/revision/main", calls, r.stdout + r.stderr)
        self.assertIn(f"/resolve/{MODEL_COMMIT}/{MODEL_FILE}", calls)
        self.assert_verified_model()
        self.assertNotIn("venv-python3", calls, f"heavy_engine = {engine} pulled a safetensors snapshot")
        self.assertNotIn("Fetching vLLM model weights", r.stdout + r.stderr)
        self.assertIn("pull docker.io/example/inference:latest", calls)
        self.assertNotIn("pull localhost/", calls)

    def test_auto_engine_pulls_the_ggufs_and_no_snapshot(self):
        self.assert_ggufs_without_a_snapshot("auto")

    def test_llamacpp_engine_pulls_the_ggufs_and_no_snapshot(self):
        self.assert_ggufs_without_a_snapshot("llamacpp")

    def test_llamacpp_vulkan_engine_pulls_the_ggufs_and_no_snapshot(self):
        self.assert_ggufs_without_a_snapshot("llamacpp-vulkan")

    def test_without_overlay_ai_firstboot_pulls_what_the_vendor_engine_serves(self):
        with open(SSOT, "rb") as fh:
            engine = tomllib.load(fh)["ai"]["heavy_engine"]
        r = self.ai_firstboot()
        calls = self.calls()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assert_verified_model()
        self.assertIn("pull docker.io/example/inference:latest", calls)
        if engine in ("vllm", "sglang"):
            self.assertIn("venv-python3 - example/model", calls)
        else:
            self.assertNotIn("venv-python3", calls, f"vendor heavy_engine = {engine}")

    def test_ai_firstboot_restarts_only_what_it_provisioned(self):
        # The first run fetches the models, so it restarts the light lane but not the
        # agent services, whose venv was already there. The retry the timer makes while
        # the database stays down provisions nothing and must restart nothing.
        r = self.ai_firstboot()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        first = self.calls()
        self.assertIn("systemctl restart mios-llm-light", first)
        self.assertNotIn("mios-agent-pipe", first)
        open(self.log, "w").close()
        r = self.ai_firstboot()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        retry = self.calls()
        self.assertNotIn("systemctl restart", retry)
        self.assertNotIn("daemon-reload", retry)
        self.assertFalse(os.path.exists(os.path.join(self.state, ".ai-firstboot-done")))

    def test_with_overlay_ai_firstboot_pulls_nothing(self):
        self.apply_overlay()
        r = self.ai_firstboot()
        calls = self.calls()
        self.assertIn("[ai].firstboot_pulls is false", r.stdout)
        self.assertEqual(0, r.returncode, r.stderr)
        for pulled in ("curl ", "venv-python3", "pull docker.io"):
            self.assertNotIn(pulled, calls)
        for name in (".ai-firstboot-done", ".models-firstboot-done-v2"):
            self.assertFalse(os.path.exists(os.path.join(self.state, name)),
                             "a skipped run must not retire the unit")
        self.assertFalse(os.path.exists(os.path.join(self.models, ".ready")))

    def firstboot(self, tool):
        self.configure_models()
        vendor = os.path.join(self.tmp, "vendor.toml")
        with open(SSOT, encoding="utf-8") as fh:
            text = fh.read()
        # The vendor [ai] declares the bound-image fleet inline, so the test fleet
        # replaces that declaration rather than appending a second definition.
        declared = re.compile(r"^firstboot_bound_images = \[\]$", re.M)
        self.assertEqual(1, len(declared.findall(text)),
                         "vendor [ai].firstboot_bound_images declaration not found")
        text = declared.sub('firstboot_bound_images = [{image = "docker.io/example/bound:latest"}]', text)
        _write(vendor, text + f'\n[[ai.firstboot_models]]\nname = "{MODEL_FILE}"\n'
               + f'source = "https://huggingface.co/{MODEL_REPO}/resolve/main/{MODEL_FILE}"\n')
        return self.tool_ran(subprocess.run([MIOSD, tool], capture_output=True, text=True,
                                            env=self.env(vendor=vendor, MIOS_TOML=vendor), timeout=60))

    def test_models_and_bound_images_both_ways(self):
        for tool, pulled, marker in (
            ("mios-models-firstboot", f"/resolve/{MODEL_COMMIT}/{MODEL_FILE}", ".models-firstboot-done-v2"),
            ("mios-bound-images-firstboot", "podman pull docker.io/example/bound", ".bound-images-firstboot-done"),
        ):
            with self.subTest(tool=tool):
                open(self.log, "w").close()
                for f in os.listdir(self.dropins):
                    os.unlink(os.path.join(self.dropins, f))
                shutil.rmtree(self.state, True)
                r = self.firstboot(tool)
                self.assertEqual(0, r.returncode, r.stdout + r.stderr)
                self.assertIn(pulled, self.calls(), r.stdout + r.stderr)
                self.assertTrue(os.path.isfile(os.path.join(self.state, marker)), r.stdout)
                if tool == "mios-models-firstboot":
                    self.assert_verified_model()
                open(self.log, "w").close()
                shutil.rmtree(self.state, True)
                self.apply_overlay()
                r = self.firstboot(tool)
                self.assertEqual(0, r.returncode, r.stderr)
                self.assertIn("[ai].firstboot_pulls is false", r.stdout)
                self.assertNotIn(pulled, self.calls())
                self.assertNotIn("curl ", self.calls())
                self.assertNotIn("podman pull", self.calls())
                self.assertFalse(os.path.exists(os.path.join(self.state, marker)))

    def test_corrupted_model_is_not_published_or_retired(self):
        self.serve_model(payload=b"corrupted transport payload")
        r = self.firstboot("mios-models-firstboot")
        self.assertEqual(0, r.returncode, r.stderr)  # boot degrades open; readiness does not
        self.assertIn("sha256 MISMATCH", r.stdout)
        self.assertFalse(os.path.exists(os.path.join(self.models, MODEL_FILE)))
        self.assertFalse(os.path.exists(os.path.join(self.models, MODEL_FILE + ".part")))
        self.assertFalse(os.path.exists(os.path.join(self.models, ".ready")))
        self.assertFalse(os.path.exists(os.path.join(self.state, ".models-firstboot-done-v2")))

    def test_unpublished_model_digest_refuses_blob_download(self):
        self.serve_model(published_digest="")
        r = self.firstboot("mios-models-firstboot")
        self.assertEqual(0, r.returncode, r.stderr)
        self.assertIn("upstream digest unavailable", r.stdout)
        self.assertNotIn(f"/resolve/{MODEL_COMMIT}/", self.calls())
        self.assertFalse(os.path.exists(os.path.join(self.models, ".ready")))
        self.assertFalse(os.path.exists(os.path.join(self.state, ".models-firstboot-done-v2")))

    def test_ai_orchestrator_preserves_failed_model_readiness(self):
        self.serve_model(payload=b"corrupted transport payload")
        r = self.ai_firstboot()
        self.assertEqual(0, r.returncode, r.stderr)
        self.assertIn("sha256 MISMATCH", r.stdout)
        self.assertIn("ggufs=missing", r.stdout)
        self.assertFalse(os.path.exists(os.path.join(self.models, ".ready")))
        self.assertFalse(os.path.exists(os.path.join(self.state, ".ai-firstboot-done")))


class TestBoundImageCompletion(Harness):
    images = ["registry.invalid/first:current", "registry.invalid/second:current",
              "registry.invalid/last:current"]

    def configure_bound(self, images=None, **policy):
        entries = [{"image": name} for name in self.images] if images is None else images
        self.vendor = os.path.join(self.tmp, "bound.toml")
        text = "[ai]\nfirstboot_pulls = true\nfirstboot_bound_images = "
        text += json.dumps(entries).replace('{"image": ', '{image = ') + "\n"
        _write(self.vendor, text)
        _write(os.path.join(self.oci, "policy.json"), json.dumps(policy))
        self.marker = os.path.join(self.state, ".bound-images-firstboot-done")

    def run_bound(self, **extra):
        return self.tool_ran(subprocess.run([MIOSD, "mios-bound-images-firstboot"], capture_output=True, text=True,
                                            env=self.env(vendor=self.vendor, MIOS_TOML=self.vendor, **extra),
                                            timeout=20))

    def cache(self):
        path = os.path.join(self.oci, "cache.json")
        with open(path) as source:
            return set(json.load(source))

    def test_one_failed_pull_retains_successes_without_retiring_retry(self):
        self.configure_bound(fail=[self.images[1]])
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Failed to pull " + self.images[1], result.stdout)
        self.assertFalse(os.path.exists(self.marker), result.stdout)
        self.assertEqual(self.cache(), {self.images[0], self.images[2]})
        for name in self.images:
            self.assertIn("podman pull " + name, self.calls())

    def test_later_retry_uses_cached_successes_then_retires_only_when_complete(self):
        self.configure_bound(fail=[self.images[1]])
        self.assertEqual(self.run_bound().returncode, 0)
        self.assertFalse(os.path.exists(self.marker))
        _write(os.path.join(self.oci, "policy.json"), "{}")
        _write(self.log, "")
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.isfile(self.marker), result.stdout)
        self.assertEqual(self.cache(), set(self.images))
        self.assertIn("podman pull " + self.images[1], self.calls())
        for name in (self.images[0], self.images[2]):
            self.assertNotIn("podman pull " + name, self.calls())
        _write(self.log, "")
        self.assertEqual(self.run_bound().returncode, 0)
        self.assertNotIn("podman ", self.calls())

    def test_offline_cached_images_complete_without_pulls(self):
        self.configure_bound(fail=self.images)
        _write(os.path.join(self.oci, "cache.json"), json.dumps(self.images))
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.isfile(self.marker), result.stdout)
        self.assertNotIn("podman pull", self.calls())

    def test_offline_missing_images_leave_retry_eligible(self):
        self.configure_bound(fail=self.images)
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(os.path.exists(self.marker), result.stdout)

    def test_disabled_layer_never_pulls_or_marks_completion(self):
        self.configure_bound()
        self.apply_overlay()
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("[ai].firstboot_pulls is false", result.stdout)
        self.assertNotIn("podman ", self.calls())
        self.assertFalse(os.path.exists(self.marker))

    def test_layered_fleet_replaces_vendor_selection(self):
        self.configure_bound()
        replacement = "registry.invalid/operator:current"
        _write(os.path.join(self.dropins, "20-bound.toml"),
               '[ai]\nfirstboot_bound_images = [{image = "' + replacement + '"}]\n')
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.isfile(self.marker), result.stdout)
        self.assertEqual(self.cache(), {replacement})

    def test_zero_pull_exit_without_cached_image_is_not_complete(self):
        self.configure_bound(missing_after_pull=[self.images[1]])
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(os.path.exists(self.marker), result.stdout)

    def test_invalid_entry_is_not_silently_retired(self):
        self.configure_bound(images=[{"image": self.images[0]}, {}])
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(os.path.exists(self.marker), result.stdout)

    def test_unavailable_runtime_never_marks_completion(self):
        self.configure_bound()
        empty_path = os.path.join(self.tmp, "empty-path")
        os.makedirs(empty_path)
        for name in ("bash", "dirname", "grep"):  # what the miosd.sh wrapper itself needs
            os.symlink(shutil.which(name), os.path.join(empty_path, name))
        result = self.run_bound(PATH=empty_path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Failed to provision " + self.images[0], result.stdout)
        self.assertFalse(os.path.exists(self.marker), result.stdout)

    def test_every_ai_key_read_is_declared_in_vendor_ssot(self):
        # A key the provisioner reads but the vendor SSOT never declares falls back
        # to its compiled default on every host and nobody is told.
        with open(SSOT, "rb") as fh:
            vendor = tomllib.load(fh)
        self.assertIsInstance(vendor["ai"]["firstboot_pulls"], bool)
        self.assertIsInstance(vendor["ai"]["firstboot_bound_images"], list)

    def test_empty_fleet_can_complete_without_runtime_calls(self):
        self.configure_bound(images=[])
        result = self.run_bound()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.isfile(self.marker), result.stdout)
        self.assertNotIn("podman ", self.calls())


class TestFlatpakInstall(Harness):
    NETWORK = "flatpak install --system --noninteractive --or-update -y flathub org.example.App"

    def run_installer(self, volume=None, **extra):
        userenv = os.path.join(self.tmp, "userenv.sh")
        _write(userenv, 'MIOS_DESKTOP_FLATPAKS="org.example.App"\n')
        self.stub("flatpak", 'case "$1" in remote-list) echo flathub ;; esac\n')
        # No MiOS-Data volume on this machine unless a test mounts one at MIOS_DATA_MP, or
        # `volume` is a mounted one-drive volume: findmnt lists it, and no partition has the label.
        self.stub("blkid")
        self.stub("findmnt", 'case "$*" in *-S*) ;; *) echo / ;' + (f" echo {shlex.quote(volume)} ;" if volume else "") + ' esac\n')
        script = self.copy("usr/libexec/mios-flatpak-install", [
            ("/usr/lib/mios/userenv.sh", userenv),
            ("/usr/share/mios/flatpak-list", os.path.join(self.tmp, "none.list")),
            ("/var/lib/mios", os.path.join(self.tmp, "var")),
        ])
        return subprocess.run(["bash", script], capture_output=True, text=True, env=self.env(**extra), timeout=60)

    def mios_data(self, status, flatpak_dir=None, volume=None):
        """A MiOS-Data tree as `stage` leaves it: <flatpak_dir>/.ostree/repo plus manifest.json,
        by default on its own; `volume` puts it as a directory at that volume's root (one drive)."""
        with open(SSOT, "rb") as fh:
            flatpak_dir = flatpak_dir or tomllib.load(fh)["field"]["mirrors"]["flatpak_dir"]
        data = os.path.join(volume or self.tmp, "MiOS-Data")
        os.makedirs(os.path.join(data, flatpak_dir, ".ostree", "repo"), exist_ok=True)
        _write(os.path.join(data, "manifest.json"), json.dumps(
            {"mirrors": {"flatpak": {"status": status, "path": "MiOS-Data/" + flatpak_dir}}}))
        return data, os.path.join(data, flatpak_dir, ".ostree", "repo")

    def test_without_overlay_flatpaks_install(self):
        r = self.run_installer()
        self.assertIn(self.NETWORK, self.calls(), r.stdout + r.stderr)
        self.assertNotIn("--sideload-repo", self.calls())

    def test_ok_mirror_on_mios_data_is_sideloaded(self):
        data, repo = self.mios_data("ok")
        r = self.run_installer(MIOS_DATA_MP=data)
        self.assertIn("flatpak install --system --noninteractive --or-update -y --sideload-repo=" + repo
                      + " flathub org.example.App", self.calls(), r.stdout + r.stderr)

    def test_mirror_dir_is_read_from_field_mirrors(self):
        _write(os.path.join(self.dropins, "60-mirror.toml"), '[field.mirrors]\nflatpak_dir = "apps"\n')
        data, repo = self.mios_data("ok", "apps")
        r = self.run_installer(MIOS_DATA_MP=data)
        self.assertTrue(repo.endswith("/apps/.ostree/repo"))
        self.assertIn("--sideload-repo=" + repo + " flathub", self.calls(), r.stdout + r.stderr)

    def test_one_drive_mirror_directory_on_a_mounted_volume_is_sideloaded(self):
        volume = os.path.join(self.tmp, "ventoy")
        _, repo = self.mios_data("ok", volume=volume)
        r = self.run_installer(volume=volume)
        self.assertIn("flatpak install --system --noninteractive --or-update -y --sideload-repo=" + repo
                      + " flathub org.example.App", self.calls(), r.stdout + r.stderr)

    def test_one_drive_volume_without_the_directory_installs_from_the_remote(self):
        volume = os.path.join(self.tmp, "ventoy")
        os.makedirs(os.path.join(volume, "other"))
        r = self.run_installer(volume=volume)
        self.assertIn(self.NETWORK, self.calls(), r.stdout + r.stderr)
        self.assertNotIn("--sideload-repo", self.calls())

    def test_skipped_mirror_falls_back_to_the_remote(self):
        data, _ = self.mios_data("skipped")
        r = self.run_installer(MIOS_DATA_MP=data)
        self.assertIn(self.NETWORK, self.calls(), r.stdout + r.stderr)
        self.assertNotIn("--sideload-repo", self.calls())
        self.assertIn("not marked ok", r.stdout)

    def test_with_overlay_nothing_installs(self):
        self.apply_overlay()
        r = self.run_installer()
        self.assertEqual(0, r.returncode, r.stderr)
        self.assertIn("[desktop].runtime_installs is false", r.stdout)
        self.assertIsNone(re.search(r"(?m)^flatpak ", self.calls()), self.calls())


@unittest.skipIf(os.name == "nt", "POSIX shell")
class TestCloudScripts(unittest.TestCase):
    SCRIPTS = [".devcontainer/cloud-shell/" + n for n in ("bootstrap.sh", "claude-code-cloud.sh", "codex-cloud.sh", "agent-environment.sh")]

    def test_scripts_parse(self):
        for rel in self.SCRIPTS:
            with self.subTest(rel):
                r = subprocess.run(["bash", "-n", os.path.join(ROOT, rel)], capture_output=True, text=True)
                self.assertEqual(0, r.returncode, r.stderr)

    def test_no_literal_image_ref_or_size(self):
        with open(SSOT, "rb") as fh:
            ref = tomllib.load(fh)["image"]["ref"]
        for rel in self.SCRIPTS:
            with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
                text = fh.read()
            with self.subTest(rel):
                self.assertNotIn(ref, text, "the image ref comes from [image].ref")
                self.assertNotIn("machine-os", text, "every cloud path runs the MiOS image, never the CI harness")

    def test_agent_environment_runs_the_versioned_script(self):
        with open(os.path.join(ROOT, ".agents/environment.json"), encoding="utf-8") as fh:
            install = json.load(fh)["install"].split()
        self.assertEqual(["bash", ".devcontainer/cloud-shell/agent-environment.sh", "install"], install)
        r = subprocess.run(["bash", os.path.join(ROOT, install[1]), "no-such-mode"], capture_output=True, text=True)
        self.assertEqual(2, r.returncode, r.stderr)

    def test_agent_environment_check_fails_without_its_tools(self):
        with tempfile.TemporaryDirectory(prefix="agent-env-") as home:
            for tool in ("dirname", "readlink"):
                os.symlink(shutil.which(tool), os.path.join(home, tool))
            r = subprocess.run([shutil.which("bash"), os.path.join(ROOT, ".devcontainer/cloud-shell/agent-environment.sh"), "check"],
                               env={"HOME": home, "PATH": home}, capture_output=True, text=True)
        self.assertNotEqual(0, r.returncode)
        self.assertIn("missing: cargo", r.stderr)

    FULL_LINE = "min_free_gb   = 80"
    CORE_LINE = "core_min_free_gb = 25"
    BUILD_LINE = "build_free_gb = 50"

    def _plant_thresholds(self, text, full, core, build=None):
        """The SSOT text with [deployment.cloud]'s three free-space thresholds replaced. Each
        line is asserted unique so a reworded SSOT fails here instead of planting nothing."""
        pairs = [(self.FULL_LINE, f"min_free_gb   = {full}"), (self.CORE_LINE, f"core_min_free_gb = {core}")]
        if build is not None:
            pairs.append((self.BUILD_LINE, f"build_free_gb = {build}"))
        for line, planted in pairs:
            self.assertEqual(1, text.count(line), line)
            text = text.replace(line, planted)
        return text

    def _preflight_fixture(self):
        """A checkout copy, a podman stub reporting a temp store that holds no image, and the
        env that points bootstrap.sh at them. Returns (fixture root, store, state dir, env, text)."""
        tmp = tempfile.mkdtemp(prefix="cloud-preflight-")
        self.addCleanup(shutil.rmtree, tmp, True)
        store = os.path.join(tmp, "store")
        os.makedirs(store)
        _write(os.path.join(tmp, "bin/podman"),
               f'#!/bin/sh\ncase "$1" in info) echo "{store}" ;; image|container) exit 1 ;; esac\n', 0o755)
        fx = os.path.join(tmp, "MiOS")
        for rel in (".devcontainer/cloud-shell/bootstrap.sh", "usr/libexec/mios/mios-toml-get",
                    "usr/lib/mios/mios_toml.py"):
            os.makedirs(os.path.dirname(os.path.join(fx, rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(fx, rel))
        with open(SSOT, encoding="utf-8") as fh:
            text = fh.read()
        state = os.path.join(tmp, "state")
        env = dict(os.environ, PATH=os.path.join(tmp, "bin") + os.pathsep + os.environ["PATH"],
                   MIOS_DEPLOYMENT_CLOUD_RUNTIME="podman", MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=state)
        env.pop("MIOS_TOML_ROOT", None)
        return fx, store, state, env, text

    def test_preflight_measures_the_store_against_the_ssot(self):
        """Free space in the runtime's store below [deployment.cloud].min_free_gb AND
        core_min_free_gb fails, naming both numbers and both images; a requirement the disk
        meets passes. Planted values make it two-sided on any disk."""
        fx, store, state, env, text = self._preflight_fixture()
        for want, rc in ((999999, 1), (0, 0)):
            with self.subTest(want=want):
                _write(os.path.join(fx, "usr/share/mios/mios.toml"), self._plant_thresholds(text, want, want))
                r = subprocess.run(["bash", os.path.join(fx, ".devcontainer/cloud-shell/bootstrap.sh"), "preflight"],
                                   capture_output=True, text=True, env=env)
                self.assertEqual(rc, r.returncode, r.stdout + r.stderr)
                if rc:
                    self.assertIn(f"{want} GB needed", r.stderr)
                    self.assertIn(f"{want} GB for the core profile", r.stderr)
                    self.assertIn(store, r.stderr)
                    self.assertTrue(os.path.isfile(os.path.join(state, "preflight.failed")))
                    self.assertFalse(os.path.exists(os.path.join(state, "image.ref")))

    def test_preflight_picks_the_core_image_when_only_it_fits(self):
        """Three planted stores: room for the full image picks [image].ref; room for the core
        profile only picks [image].core_ref and says so; room for neither fails (above). The
        choice is recorded in $STATE/image.ref and `status` names that image and its profile,
        so `mios-dev status` says which image a session runs."""
        with open(SSOT, "rb") as fh:
            image = tomllib.load(fh)["image"]
        full_ref, core_ref = image["ref"], image["core_ref"]
        self.assertNotEqual(full_ref, core_ref)
        fx, store, state, env, text = self._preflight_fixture()
        script = os.path.join(fx, ".devcontainer/cloud-shell/bootstrap.sh")
        cases = (("full", 0, 0, full_ref), ("core-only", 999999, 0, core_ref), ("full-over-core", 0, 999999, full_ref))
        for name, full, core, want_ref in cases:
            with self.subTest(name):
                shutil.rmtree(state, True)
                _write(os.path.join(fx, "usr/share/mios/mios.toml"), self._plant_thresholds(text, full, core))
                r = subprocess.run(["bash", script, "preflight"], capture_output=True, text=True, env=env)
                self.assertEqual(0, r.returncode, r.stdout + r.stderr)
                with open(os.path.join(state, "image.ref"), encoding="utf-8") as fh:
                    self.assertEqual(want_ref, fh.read().strip())
                profile = "core" if want_ref == core_ref else "full"
                self.assertIn(f"image: {want_ref} (the {profile} profile)", r.stderr)
                if profile == "core":
                    self.assertIn("holds the core profile", r.stderr)
                    self.assertIn(f"not the full image ({full} GB)", r.stderr)
                s = subprocess.run(["bash", script, "status"], capture_output=True, text=True, env=env)
                self.assertEqual(3, s.returncode, s.stdout + s.stderr)
                self.assertIn(f"MiOS image {want_ref} (the {profile} profile) is not pulled", s.stdout)
                other = full_ref if want_ref == core_ref else core_ref
                self.assertNotIn(other, s.stdout, "status must name only the chosen image")

    def _claude_code_fixture(self, min_free_gb):
        """A MiOS checkout copy whose SSOT plants min_free_gb (and the core profile's
        core_min_free_gb, the same value, so the fallback cannot turn a planted failure
        into a core pull), a runtime stub that reports a temp store and holds no image,
        and tailscale stubs so the tailnet step fails fast and installs nothing.
        Returns (fixture root, env, stub log, state dir, wrapper)."""
        tmp = tempfile.mkdtemp(prefix="cloud-claude-code-")
        self.addCleanup(shutil.rmtree, tmp, True)
        store = os.path.join(tmp, "store")
        os.makedirs(store)
        log = os.path.join(tmp, "calls.log")
        _write(os.path.join(tmp, "bin/podman"),
               '#!/bin/sh\nprintf "podman %s\\n" "$*" >> "$STUB_LOG"\n'
               f'case "$1" in info) echo "{store}" ;; image|container) exit 1 ;; esac\n', 0o755)
        for name in ("tailscale", "tailscaled"):
            _write(os.path.join(tmp, "bin", name), STUB, 0o755)
        fx = os.path.join(tmp, "MiOS")
        for rel in (".devcontainer/cloud-shell/bootstrap.sh", ".devcontainer/devcontainer.json",
                    ".devcontainer/artifact-builder/devcontainer.json", "usr/libexec/mios/mios-toml-get",
                    "usr/lib/mios/mios_toml.py"):
            os.makedirs(os.path.dirname(os.path.join(fx, rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(fx, rel))
        with open(SSOT, encoding="utf-8") as fh:
            text = fh.read()
        # All three planted: the builder config adds build_free_gb, and a CI runner's free
        # space must not decide the passing case.
        _write(os.path.join(fx, "usr/share/mios/mios.toml"), self._plant_thresholds(text, min_free_gb, min_free_gb, 0))
        state = os.path.join(tmp, "state")
        wrapper = os.path.join(tmp, "bin-local/mios-dev")
        env = dict(os.environ, PATH=os.path.join(tmp, "bin") + os.pathsep + os.environ["PATH"], STUB_LOG=log,
                   MIOS_DEPLOYMENT_CLOUD_RUNTIME="podman", MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=state,
                   MIOS_DEPLOYMENT_CLOUD_WRAPPER=wrapper)
        env.pop("MIOS_TOML_ROOT", None)
        return fx, env, log, state, wrapper

    @unittest.skipUnless(os.geteuid() == 0, "claude-code provisions as root (tailnet)")
    def test_claude_code_installs_mios_dev_before_the_preflight(self):
        """The Claude Code setup degrades open: when the store cannot hold the image the
        wrapper is still installed, no pull starts, and `status` (what `mios-dev` runs)
        names the recorded preflight cause with both numbers. With room, the same run
        installs the wrapper and starts the background pull."""
        fx, env, log, state, wrapper = self._claude_code_fixture(999999)
        script = os.path.join(fx, ".devcontainer/cloud-shell/bootstrap.sh")
        r = subprocess.run(["bash", script, "claude-code"], capture_output=True, text=True, env=env, timeout=120)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertTrue(os.access(wrapper, os.X_OK), "mios-dev must exist although the preflight failed")
        with open(wrapper, encoding="utf-8") as fh:
            self.assertIn(f"bash {script} enter", fh.read())
        self.assertTrue(os.path.isfile(os.path.join(state, "preflight.failed")))
        with open(log, encoding="utf-8") as fh:
            self.assertNotIn("podman pull", fh.read(), "a failed preflight must not start the pull")
        s = subprocess.run(["bash", script, "status"], capture_output=True, text=True, env=env, timeout=60)
        self.assertEqual(1, s.returncode, s.stdout + s.stderr)
        self.assertIn("the preflight failed", s.stdout)
        self.assertIn("999999 GB needed", s.stdout)

        fx, env, log, state, wrapper = self._claude_code_fixture(0)
        script = os.path.join(fx, ".devcontainer/cloud-shell/bootstrap.sh")
        r = subprocess.run(["bash", script, "claude-code"], capture_output=True, text=True, env=env, timeout=120)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertTrue(os.access(wrapper, os.X_OK))
        self.assertFalse(os.path.exists(os.path.join(state, "preflight.failed")))
        for _ in range(50):
            if os.path.exists(os.path.join(state, "pull.rc")):
                break
            time.sleep(0.1)
        with open(log, encoding="utf-8") as fh:
            self.assertIn("podman pull", fh.read(), "a passed preflight starts the background pull")
        self.assertIn("pulling", r.stderr)


class TestSshCert(unittest.TestCase):
    """`bootstrap.sh ssh-cert` hands the tailnet node's socket, a private state
    dir and the cloud SSOT tiers to `mios-ssh-ca request`, then Includes the
    ssh_config it wrote from [deployment.cloud.ssh].config_dropin. The client is
    a stub from MIOS_NATIVE_BIN_DIR that records its argv and environment."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="cloud-ssh-cert-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        t = self.tmp
        self.fx = os.path.join(t, "MiOS")
        for rel in (".devcontainer/cloud-shell/bootstrap.sh", "usr/libexec/mios/mios-toml-get",
                    "usr/lib/mios/mios_toml.py"):
            os.makedirs(os.path.dirname(os.path.join(self.fx, rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(self.fx, rel))
        with open(SSOT, encoding="utf-8") as fh:
            text = fh.read()
        line = 'config_dropin = "/etc/ssh/ssh_config.d/50-mios-user-ca.conf"'
        self.assertEqual(1, text.count(line))
        self.dropin = os.path.join(t, "etc-ssh/ssh_config.d/50-mios-user-ca.conf")
        _write(os.path.join(self.fx, "usr/share/mios/mios.toml"), text.replace(line, f'config_dropin = "{self.dropin}"'))
        self.native = os.path.join(t, "native")
        # The getter itself must not see MIOS_NATIVE_BIN_DIR, or it would dispatch to this wrapper.
        _write(os.path.join(self.native, "mios-toml-get"),
               f'#!/bin/sh\nunset MIOS_NATIVE_BIN_DIR\nexec python3 {self.fx}/usr/libexec/mios/mios-toml-get "$@"\n', 0o755)
        self.calls = os.path.join(t, "calls.jsonl")
        _write(os.path.join(self.native, "mios-ssh-ca"),
               "#!/usr/bin/env python3\nimport json, os, sys\n"
               f"open({self.calls!r}, 'a').write(json.dumps({{'argv': sys.argv[1:], 'env': "
               "{k: v for k, v in os.environ.items() if k.startswith('MIOS_')}}) + '\\n')\n"
               "d = sys.argv[sys.argv.index('--dir') + 1]\n"
               "open(os.path.join(d, 'ssh_config'), 'w').write('Host mios\\n')\n"
               "sys.exit(int(os.environ.get('STUB_RC', '0')))\n", 0o755)
        for tool in ("ssh", "ssh-keygen"):
            _write(os.path.join(t, "bin", tool), "#!/bin/sh\nexit 0\n", 0o755)
        self.state = os.path.join(t, "state")
        self.sock = os.path.join(self.state, "tailscale/tailscaled.sock")
        self.env = dict(os.environ, PATH=os.path.join(t, "bin") + os.pathsep + os.environ["PATH"],
                        MIOS_NATIVE_BIN_DIR=self.native, MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=self.state)
        for k in ("MIOS_TOML_ROOT", "MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_HOST_TOML_D"):
            self.env.pop(k, None)

    def run_mode(self, **extra):
        return subprocess.run(["bash", os.path.join(self.fx, ".devcontainer/cloud-shell/bootstrap.sh"), "ssh-cert"],
                              capture_output=True, text=True, env=dict(self.env, **extra))

    def calls_made(self):
        if not os.path.exists(self.calls):
            return []
        with open(self.calls, encoding="utf-8") as fh:
            return [json.loads(l) for l in fh]

    def make_socket(self):
        import socket
        os.makedirs(os.path.dirname(self.sock), exist_ok=True)
        s = socket.socket(socket.AF_UNIX)
        s.bind(self.sock)
        self.addCleanup(s.close)

    def test_without_a_tailnet_node_it_asks_for_none(self):
        r = self.run_mode()
        self.assertNotEqual(0, r.returncode)
        self.assertIn("run bootstrap.sh tailnet first", r.stderr)
        self.assertEqual([], self.calls_made())

    def test_it_requests_over_the_node_socket_with_the_cloud_tiers(self):
        self.make_socket()
        os.makedirs(os.path.dirname(self.dropin))
        r = self.run_mode()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        [call] = self.calls_made()
        ssh_dir = os.path.join(self.state, "ssh")
        self.assertEqual(["request", "--dir", ssh_dir, "--socket", self.sock], call["argv"])
        self.assertEqual(os.path.join(self.fx, "usr/share/mios/mios.toml"), call["env"]["MIOS_VENDOR_TOML"])
        self.assertEqual(os.path.join(self.state, "tailscale/mios.d"), call["env"]["MIOS_HOST_TOML_D"])
        self.assertEqual(0o700, os.stat(ssh_dir).st_mode & 0o777)
        if os.geteuid() != 0:  # only root can add to the system's ssh_config
            self.assertIn(f"use ssh -F {ssh_dir}/ssh_config", r.stderr)
            return
        with open(self.dropin, encoding="utf-8") as fh:
            self.assertIn(f"\nInclude {ssh_dir}/ssh_config\n", fh.read())

    def test_no_dropin_directory_means_no_system_file(self):
        self.make_socket()
        r = self.run_mode()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("use ssh -F", r.stderr)
        self.assertFalse(os.path.exists(os.path.dirname(self.dropin)))

    def test_a_refused_request_fails_and_includes_nothing(self):
        self.make_socket()
        os.makedirs(os.path.dirname(self.dropin))
        r = self.run_mode(STUB_RC="1")
        self.assertNotEqual(0, r.returncode)
        self.assertFalse(os.path.exists(self.dropin))

    def test_claude_code_setup_starts_it_in_the_background(self):
        with open(BOOTSTRAP, encoding="utf-8") as fh:
            body = fh.read().split("\nclaude_code() {", 1)[1].split("\n}\n", 1)[0]
        tail = body.split("( tailnet )", 1)[1]
        self.assertRegex(tail, r'setsid nohup bash "\$SELF" ssh-cert >> "\$STATE/ssh-cert\.log" 2>&1 < /dev/null &')



GCE_KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID7YQhhJamADFnQC48a+BMbNp2s8OBI7xu7VHOju+Grs test@gce"
TS_KEY = "tskey-auth-kTESTONLY0CNTRL-0123456789abcdefTESTONLY"


@unittest.skipIf(os.name == "nt", "bootstrap.sh is POSIX shell")
class TestGceNode(unittest.TestCase):
    """`bootstrap.sh gce-up` makes a Compute Engine VM that BOOTS [image].ref: a Fedora
    CoreOS boot image whose Ignition config switches it to the MiOS image on first boot.
    The real bootstrap.sh and resolver run against the checkout's vendor SSOT (or a
    rewritten copy); gcloud, bootc, rpm-ostree and systemctl are recording stubs."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="cloud-gce-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.bin = os.path.join(self.tmp, "bin")
        self.log = os.path.join(self.tmp, "calls.log")
        open(self.log, "w").close()
        with open(SSOT, "rb") as fh:
            self.ssot = tomllib.load(fh)
        self.gce = self.ssot["deployment"]["cloud"]["gce"]
        self.ref = self.ssot["image"]["ref"]
        self.keys = os.path.join(self.tmp, "authorized_keys")
        _write(self.keys, "# the coordinator\n" + GCE_KEY + "\n")
        self.tskey = os.path.join(self.tmp, "tskey")
        _write(self.tskey, TS_KEY + "\n", 0o600)
        # gcloud records its argv and keeps a copy of the user-data it was handed.
        _write(os.path.join(self.bin, "gcloud"),
               '#!/bin/sh\nprintf "gcloud %s\\n" "$*" >> "$STUB_LOG"\n'
               'for a in "$@"; do case "$a" in user-data=*) cp "${a#user-data=}" "$STUB_LOG.ign";; esac; done\n',
               0o755)

    def env(self, vendor=SSOT, **extra):
        e = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        e.update(PATH=self.bin + os.pathsep + os.environ["PATH"], STUB_LOG=self.log,
                 MIOS_VENDOR_TOML=vendor, MIOS_VENDOR_TOML_D=os.path.join(self.tmp, "none.d"),
                 MIOS_HOST_TOML=os.path.join(self.tmp, "etc/mios.toml"),
                 MIOS_HOST_TOML_D=os.path.join(self.tmp, "etc/mios.d"),
                 MIOS_USER_TOML=os.path.join(self.tmp, "user/mios.toml"),
                 MIOS_USER_TOML_D=os.path.join(self.tmp, "user/mios.d"),
                 MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=os.path.join(self.tmp, "state"))
        e.update(extra)
        return e

    def bootstrap(self, *args, **env):
        return subprocess.run(["bash", BOOTSTRAP, *args], capture_output=True, text=True, env=self.env(**env))

    def ignition(self, **env):
        r = self.bootstrap("gce-ignition", **env)
        self.assertEqual(0, r.returncode, r.stderr)
        return json.loads(r.stdout)

    def vendor_with(self, old, new):
        with open(SSOT, encoding="utf-8") as fh:
            text = fh.read()
        self.assertEqual(1, text.count(old), f"mios.toml no longer holds exactly one {old!r}")
        path = os.path.join(self.tmp, "vendor.toml")
        _write(path, text.replace(old, new))
        return path

    @staticmethod
    def files(doc):
        import base64
        return {f["path"]: (f["mode"], base64.b64decode(f["contents"]["source"].split(",", 1)[1]).decode())
                for f in doc["storage"]["files"]}

    @staticmethod
    def units(doc):
        return {u["name"]: u for u in doc["systemd"]["units"]}

    def test_ssot_boots_fedora_coreos_not_a_container_host(self):
        self.assertEqual("fedora-coreos-cloud", self.gce["image_project"])
        self.assertTrue(self.gce["image_family"].startswith("fedora-coreos-"))
        self.assertNotIn("container", self.gce, "the VM boots the image; it is no podman container host")
        with open(BOOTSTRAP, encoding="utf-8") as fh:
            text = fh.read()
        gce = text[text.index("\ngce_ignition() {"):text.index("\ngce_down() {")]
        for retired in ("startup-script", "podman", "apt-get", "ubuntu"):
            self.assertNotIn(retired, gce, "the GCE node boots MiOS; it never runs it in a container")

    def test_ignition_switches_the_node_to_the_ssot_image(self):
        doc = self.ignition()
        self.assertEqual({"version": self.gce["ignition_version"]}, doc["ignition"])
        files, units = self.files(doc), self.units(doc)
        mode, rebase = files["/etc/mios-cloud/rebase.sh"]
        self.assertEqual(0o755, mode)
        self.assertIn("REF=" + shlex.quote(self.ref) + "\n", rebase)
        self.assertIn('bootc switch "$REF"', rebase)
        self.assertIn('rpm-ostree rebase "ostree-unverified-registry:$REF"', rebase)
        r = subprocess.run(["bash", "-n"], input=rebase, capture_output=True, text=True)
        self.assertEqual(0, r.returncode, r.stderr)
        unit = units["mios-cloud-rebase.service"]
        self.assertTrue(unit["enabled"])
        self.assertIn("ConditionPathExists=!" + self.gce["rebase_stamp"], unit["contents"])
        self.assertIn("After=network-online.target", unit["contents"])
        self.assertEqual({"name": "zincati.service", "mask": True}, units["zincati.service"])
        self.assertIn("bootc status", units["mios-cloud-report.service"]["contents"])
        self.assertIn("StandardOutput=journal+console", units["mios-cloud-report.service"]["contents"])
        # Ignition 3.x shape: every file has an absolute path, an int mode and a data URL.
        for f in doc["storage"]["files"]:
            self.assertTrue(f["path"].startswith("/") and isinstance(f["mode"], int))
            self.assertTrue(f["contents"]["source"].startswith("data:;base64,"))

    def run_rebase(self, bootc):
        """The rendered rebase script under stubs; bootc: 'ok', 'fail' or None (absent)."""
        rebase = self.files(self.ignition())["/etc/mios-cloud/rebase.sh"][1]
        stamp = os.path.join(self.tmp, "rebased")
        self.assertIn("STAMP=" + self.gce["rebase_stamp"] + "\n", rebase)
        rebase = rebase.replace("STAMP=" + self.gce["rebase_stamp"] + "\n", "STAMP=" + shlex.quote(stamp) + "\n")
        sbin = os.path.join(self.tmp, "sbin")
        stub = '#!/bin/sh\nprintf "%s %s\\n" "$(basename "$0")" "$*" >> "$STUB_LOG"\n'
        for name, rc in (("systemctl", 0), ("rpm-ostree", int(os.environ.get("_RPMOSTREE_RC", "0")))):
            _write(os.path.join(sbin, name), stub + f"exit {rc}\n", 0o755)
        if bootc:
            _write(os.path.join(sbin, "bootc"), stub + ("exit 0\n" if bootc == "ok" else "exit 1\n"), 0o755)
        elif os.path.exists(os.path.join(sbin, "bootc")):
            os.unlink(os.path.join(sbin, "bootc"))
        # A private PATH: the stubs plus only the host tools the script runs, so a host
        # bootc or rpm-ostree (a Fedora bootc CI container has both) can never leak in.
        tools = os.path.join(self.tmp, "tools")
        os.makedirs(tools, exist_ok=True)
        for name in ("sh", "basename", "dirname", "install"):
            link = os.path.join(tools, name)
            if not os.path.lexists(link):
                os.symlink(shutil.which(name), link)
        r = subprocess.run([shutil.which("bash"), "-c", rebase], capture_output=True, text=True,
                           env={"PATH": sbin + os.pathsep + tools, "STUB_LOG": self.log})
        with open(self.log, encoding="utf-8") as fh:
            return r, fh.read(), stamp

    def test_rebase_prefers_bootc_and_falls_back_to_rpm_ostree(self):
        r, calls, stamp = self.run_rebase("ok")
        self.assertEqual(0, r.returncode, r.stderr)
        self.assertIn(f"bootc switch {self.ref}\n", calls)
        self.assertNotIn("rpm-ostree", calls)
        self.assertIn("systemctl reboot", calls)
        with open(stamp) as fh:
            self.assertEqual(self.ref + "\n", fh.read())
        for bootc in (None, "fail"):
            with self.subTest(bootc=bootc):
                os.unlink(stamp)
                open(self.log, "w").close()
                r, calls, stamp = self.run_rebase(bootc)
                self.assertEqual(0, r.returncode, r.stderr)
                self.assertIn(f"rpm-ostree rebase ostree-unverified-registry:{self.ref}\n", calls)
                self.assertIn("systemctl reboot", calls)
                self.assertTrue(os.path.isfile(stamp))

    def test_a_failed_rebase_neither_stamps_nor_reboots(self):
        with mock.patch.dict(os.environ, {"_RPMOSTREE_RC": "1"}):
            r, calls, stamp = self.run_rebase(None)
        self.assertNotEqual(0, r.returncode)
        self.assertNotIn("systemctl reboot", calls)
        self.assertFalse(os.path.exists(stamp), "a failed rebase must stay retryable")

    def test_core_login_gets_only_the_supplied_keys(self):
        user = self.ignition()["passwd"]["users"]
        self.assertEqual([{"name": self.gce["ssh_user"]}], user, "no key file -> no keys")
        user = self.ignition(MIOS_DEPLOYMENT_CLOUD_GCE_SSH_AUTHORIZED_KEYS_FILE=self.keys)["passwd"]["users"]
        self.assertEqual([{"name": self.gce["ssh_user"], "sshAuthorizedKeys": [GCE_KEY]}], user)
        _write(self.keys, GCE_KEY + "\nnot a key\n")
        r = self.bootstrap("gce-ignition", MIOS_DEPLOYMENT_CLOUD_GCE_SSH_AUTHORIZED_KEYS_FILE=self.keys)
        self.assertNotEqual(0, r.returncode)
        self.assertIn("not a public key", r.stderr)

    def test_tailnet_key_lands_private_and_is_removed_once_running(self):
        node_key = self.gce["node_auth_key_file"]
        doc = self.ignition()
        self.assertNotIn(node_key, self.files(doc))
        self.assertNotIn("mios-cloud-authkey-cleanup.service", self.units(doc))
        self.assertNotIn("auth_key_file", self.files(doc)[self.gce["dropin"]][1])

        doc = self.ignition(MIOS_DEPLOYMENT_CLOUD_GCE_TAILSCALE_AUTH_KEY_FILE=self.tskey)
        files = self.files(doc)
        self.assertEqual((0o600, TS_KEY + "\n"), files[node_key])
        self.assertIn({"path": os.path.dirname(node_key), "mode": 0o700}, doc["storage"]["directories"])
        self.assertIn(f"auth_key_file = {json.dumps(node_key)}", files[self.gce["dropin"]][1])
        for path, (_, text) in files.items():
            if path != node_key:
                self.assertNotIn(TS_KEY, text, f"the key leaked into {path}")
        cleanup = self.units(doc)["mios-cloud-authkey-cleanup.service"]
        self.assertTrue(cleanup["enabled"])
        self.assertIn("rm -f -- " + node_key, cleanup["contents"])
        self.assertIn('BackendState', cleanup["contents"])
        self.assertIn("WantedBy=mios-tailscale-sync.service", cleanup["contents"])

        for bad, mode, why in (("tskey-ok\n", 0o644, "must be mode 0600"),
                               ("hunter2\n", 0o600, "one tskey- pre-auth key")):
            with self.subTest(why=why):
                _write(self.tskey, bad, mode)
                r = self.bootstrap("gce-ignition", MIOS_DEPLOYMENT_CLOUD_GCE_TAILSCALE_AUTH_KEY_FILE=self.tskey)
                self.assertNotEqual(0, r.returncode)
                self.assertIn(why, r.stderr)

    def test_node_dropins_layer_kernel_tailnet_over_the_cloud_overlay(self):
        files = self.files(self.ignition())
        cloud, gce = self.ssot["deployment"]["cloud"]["dropin"], self.gce["dropin"]
        self.assertLess(os.path.basename(cloud), os.path.basename(gce), "the node drop-in must sort last")
        host_d = os.path.join(self.tmp, "etc/mios.d")

        def get(*key):
            r = subprocess.run([TOML_GET, *key], capture_output=True, text=True, env=self.env())
            self.assertEqual(0, r.returncode, r.stderr)
            return r.stdout.strip()
        _write(os.path.join(host_d, os.path.basename(cloud)), files[cloud][1])
        self.assertEqual("userspace", get("tailscale", "mode"), "control: the cloud overlay alone")
        _write(os.path.join(host_d, os.path.basename(gce)), files[gce][1])
        self.assertEqual("kernel", get("tailscale", "mode"))
        self.assertEqual("false", get("tailscale", "shields_up").lower())
        self.assertEqual("false", get("tailscale.auth_key_mint", "enabled").lower())
        self.assertEqual("headless", get("blade", "type"), "the cloud overlay still applies")

    def test_pull_secret_is_fetched_on_the_node_never_put_in_metadata(self):
        rebase = self.files(self.ignition())["/etc/mios-cloud/rebase.sh"][1]
        self.assertIn("PULL_SECRET=''", rebase)
        doc = self.ignition(MIOS_DEPLOYMENT_CLOUD_GCE_PULL_SECRET="mios-ghcr-auth")
        rebase = self.files(doc)["/etc/mios-cloud/rebase.sh"][1]
        self.assertIn("PULL_SECRET=mios-ghcr-auth\n", rebase)
        self.assertIn("secretmanager.googleapis.com", rebase)
        self.assertIn("AUTH_FILE=" + self.gce["auth_file"], rebase)
        self.assertIn('-H @- ', rebase, "the bearer token goes on stdin, never argv")
        r = self.bootstrap("gce-ignition", MIOS_DEPLOYMENT_CLOUD_GCE_PULL_SECRET="a/b;rm")
        self.assertNotEqual(0, r.returncode)
        self.assertIn("not a Secret Manager secret id", r.stderr)

    def test_gce_up_creates_a_coreos_vm_with_ignition_user_data(self):
        r = self.bootstrap("gce-up", MIOS_DEPLOYMENT_CLOUD_GCE_TAILSCALE_AUTH_KEY_FILE=self.tskey)
        self.assertEqual(0, r.returncode, r.stderr)
        with open(self.log, encoding="utf-8") as fh:
            argv = shlex.split(fh.read().splitlines()[0])
        self.assertEqual(["gcloud", "compute", "instances", "create", self.gce["instance"]], argv[:5])
        for flag, value in (("--image-family", self.gce["image_family"]),
                            ("--image-project", self.gce["image_project"]),
                            ("--machine-type", self.gce["machine_type"]),
                            ("--boot-disk-size", f'{self.gce["boot_disk_gb"]}GB'),
                            ("--boot-disk-type", self.gce["boot_disk_type"]),
                            ("--zone", self.gce["zone"])):
            self.assertEqual(value, argv[argv.index(flag) + 1], flag)
        meta = argv[argv.index("--metadata-from-file") + 1]
        self.assertTrue(meta.startswith("user-data="), meta)
        self.assertNotIn("--scopes", argv, "no pull secret -> default scopes")
        self.assertNotIn(TS_KEY, " ".join(argv) + r.stdout + r.stderr, "the key is in no argv or log")
        with open(self.log + ".ign", encoding="utf-8") as fh:
            self.assertIn(self.gce["node_auth_key_file"], self.files(json.load(fh)))
        self.assertFalse(os.path.exists(meta.split("=", 1)[1]), "the rendered user-data is removed")

        open(self.log, "w").close()
        r = self.bootstrap("gce-up", MIOS_DEPLOYMENT_CLOUD_GCE_PULL_SECRET="mios-ghcr-auth")
        self.assertEqual(0, r.returncode, r.stderr)
        with open(self.log, encoding="utf-8") as fh:
            argv = shlex.split(fh.read().splitlines()[0])
        self.assertEqual("cloud-platform", argv[argv.index("--scopes") + 1])

    def test_gce_up_refuses_a_disk_too_small_for_two_deployments(self):
        need = 2 * self.ssot["deployment"]["cloud"]["min_free_gb"]
        r = self.bootstrap("gce-up", MIOS_DEPLOYMENT_CLOUD_GCE_BOOT_DISK_GB=str(need - 1))
        self.assertNotEqual(0, r.returncode)
        self.assertIn(f"below the {need} GB", r.stderr)
        with open(self.log, encoding="utf-8") as fh:
            self.assertEqual("", fh.read(), "no VM is created")
        r = self.bootstrap("gce-up", MIOS_DEPLOYMENT_CLOUD_GCE_BOOT_DISK_GB=str(need))
        self.assertEqual(0, r.returncode, r.stderr)


@unittest.skipIf(os.name == "nt", "POSIX build-entry execution contract")
class TestGetterExecutableContract(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-getter-exec-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.project = self.root / "selected source"
        vendor = self.project / "usr/share/mios"
        vendor.mkdir(parents=True)
        (vendor / "mios.toml").write_text('[probe]\nvalue="selected-source"\n', encoding="utf-8")
        self.cold = self.project / "usr/libexec/mios/mios-toml-get"
        self.cold.parent.mkdir(parents=True)
        shutil.copy2(TOML_GET, self.cold)
        library = self.project / "usr/lib/mios"
        library.mkdir(parents=True)
        shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_toml.py"), library / "mios_toml.py")
        with open(BOOTSTRAP, encoding="utf-8") as stream:
            text = stream.read()
        self.ssot = re.search(r"(?ms)^ssot\(\) \{.*?^\}", text).group(0)
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.interpreter_log = self.root / "python-called"
        _write(str(self.tools / "python3"),
               '#!/bin/sh\nprintf x >> "$MIOS_TEST_PYTHON_LOG"\n'
               'exec "$MIOS_TEST_PYTHON" "$@"\n', 0o755)

    def env(self, helper):
        environment = {key: value for key, value in os.environ.items() if not key.startswith("MIOS_")}
        environment.update(MIOS_TOML_GET=str(helper), MIOS_TEST_ROOT=str(self.project),
                           MIOS_VENDOR_TOML=str(self.project / "usr/share/mios/mios.toml"),
                           MIOS_RESOLVER_NATIVE="0", MIOS_TEST_PYTHON=sys.executable,
                           MIOS_TEST_PYTHON_LOG=str(self.interpreter_log),
                           PATH=str(self.tools) + os.pathsep + environment["PATH"])
        return environment

    def query(self, helper):
        script = 'set -euo pipefail\ndie() { echo "$*" >&2; exit 1; }\nROOT="$MIOS_TEST_ROOT"\n'
        return subprocess.run(["bash", "-c", script + self.ssot + "\nssot --vendor probe value\n"],
                              env=self.env(helper), text=True, capture_output=True, timeout=30)

    def dispatch(self, **selected):
        # Exercise the real Python delegator directly. bootstrap.ssot itself
        # already bypasses the delegator when a native catalog is configured.
        environment = self.env(self.cold)
        environment.update(MIOS_TOML_ROOT=str(self.project))
        environment.update(selected)
        return subprocess.run([sys.executable, str(self.cold), "--vendor", "probe", "value"],
                              env=environment, text=True, capture_output=True, timeout=10)

    def test_python_delegator_catalog_is_exclusive_and_dev_checkout_order_is_preserved(self):
        release = self.project / "tools/native/target/release/mios-toml-get"
        debug = self.project / "tools/native/target/debug/mios-toml-get"
        catalog = self.root / "fresh native catalog"
        fresh = catalog / "mios-toml-get"
        for path, marker in [(release, "checkout-release"), (debug, "checkout-debug"),
                             (fresh, "catalog-fresh")]:
            _write(str(path), '#!/bin/sh\nprintf "' + marker + '\\n"\n', 0o755)
        selected = self.dispatch(MIOS_NATIVE_BIN_DIR=str(catalog))
        self.assertEqual((selected.returncode, selected.stdout), (0, "catalog-fresh\n"), selected.stderr)
        development = self.dispatch()
        self.assertEqual((development.returncode, development.stdout), (0, "checkout-release\n"), development.stderr)
        release.unlink()
        development = self.dispatch()
        self.assertEqual((development.returncode, development.stdout), (0, "checkout-debug\n"), development.stderr)
        fresh.unlink()
        refused = self.dispatch(MIOS_NATIVE_BIN_DIR=str(catalog))
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(refused.stdout, "")
        self.assertIn("configured native getter", refused.stderr)

    def test_python_delegator_rejects_bad_or_recursive_explicit_catalog_without_fallback(self):
        catalog = self.root / "selected catalog"
        candidate = catalog / "mios-toml-get"
        _write(str(candidate), "not executable\n", 0o644)
        refused = self.dispatch(MIOS_NATIVE_BIN_DIR=str(catalog))
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(refused.stdout, "")
        self.assertIn("configured native getter", refused.stderr)
        candidate.unlink()
        candidate.symlink_to(self.cold)
        refused = self.dispatch(MIOS_NATIVE_BIN_DIR=str(catalog))
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(refused.stdout, "")
        self.assertIn("recursive", refused.stderr)
        candidate.unlink()
        # Executable mode alone is not enough: an execution error must not
        # silently select a host binary or the cold Python resolver either.
        candidate.write_bytes(b"\x7fELFnot-a-real-executable")
        candidate.chmod(0o755)
        refused = self.dispatch(MIOS_NATIVE_BIN_DIR=str(catalog))
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(refused.stdout, "")
        self.assertIn("configured native getter could not be executed", refused.stderr)

    def test_python_delegator_system_root_prefers_installed_and_excludes_its_own_image(self):
        namespace = runpy.run_path(str(self.cold), run_name="mios_getter_selection_probe")
        canonical = "/usr/bin/mios-toml-get"
        cached = "/tools/native/target/release/mios-toml-get"
        present = {canonical, cached}
        with mock.patch.dict(os.environ, {"MIOS_TOML_ROOT": "/"}, clear=True), \
                mock.patch("os.path.isfile", side_effect=lambda path: path in present), \
                mock.patch("os.access", return_value=True), \
                mock.patch("os.path.samefile", return_value=False):
            self.assertEqual(namespace["_native_bin"](), canonical)
        with mock.patch.dict(os.environ, {"MIOS_ROOT": "/"}, clear=True), \
                mock.patch("os.path.isfile", side_effect=lambda path: path in present), \
                mock.patch("os.access", return_value=True), \
                mock.patch("os.path.samefile", side_effect=lambda path, source: path == canonical):
            self.assertEqual(namespace["_native_bin"](), cached)
        alias = self.root / "system-root-alias"
        alias.symlink_to("/", target_is_directory=True)
        present = {canonical, str(alias / "tools/native/target/release/mios-toml-get")}
        with mock.patch.dict(os.environ, {"MIOS_TOML_ROOT": str(alias)}, clear=True), \
                mock.patch("os.path.isfile", side_effect=lambda path: path in present), \
                mock.patch("os.access", return_value=True), \
                mock.patch("os.path.samefile", return_value=False):
            self.assertEqual(namespace["_native_bin"](), canonical)
        self.assertTrue(self.cold.read_bytes().startswith(b"#!/usr/bin/env python3\n"))

    def test_cold_python_shebang_and_hot_native_elf_are_both_executed(self):
        cold = self.query(self.cold)
        self.assertEqual((cold.returncode, cold.stdout), (0, "selected-source\n"), cold.stderr)
        self.assertTrue(self.interpreter_log.exists(), "cold helper must use its own shebang")
        self.interpreter_log.unlink()
        native = (os.environ.get("MIOS_TEST_NATIVE_TOML_GET")
                  or shutil.which("mios-toml-get")
                  or "/usr/bin/mios-toml-get")
        self.assertEqual(Path(native).read_bytes()[:4], b"\x7fELF",
                         "an actual native ELF is required for the hot-helper control")
        hot = self.root / "native getter"
        shutil.copy2(native, hot)
        result = self.query(hot)
        self.assertEqual((result.returncode, result.stdout), (0, "selected-source\n"), result.stderr)
        self.assertFalse(self.interpreter_log.exists(), "native helper must never be interpreted by Python")

    def test_missing_explicit_helper_does_not_fall_back_to_the_host(self):
        result = self.query(self.root / "missing-getter")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("getter", result.stderr)
        self.assertFalse(self.interpreter_log.exists())

    def test_phase49_requires_staged_getter_before_policy_or_download_work(self):
        calls = self.root / "external-calls"
        for name in ("cosign", "curl", "skopeo"):
            _write(str(self.tools / name), f'#!/bin/sh\nprintf "{name}\\n" >> "{calls}"\nexit 1\n', 0o755)
        environment = self.env(self.root / "missing-getter")
        result = subprocess.run(["bash", os.path.join(ROOT, "automation/49-cosign-policy.sh")],
                                env=environment, text=True, capture_output=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("getter must be staged before signing-policy work", result.stderr)
        self.assertFalse(calls.exists(), "cold dependency failure must precede policy/download side effects")

    def test_containerfile_stages_native_catalog_before_toolchain_and_phase_execution(self):
        with open(os.path.join(ROOT, "Containerfile"), encoding="utf-8") as stream:
            text = stream.read()
        copy = text.index("COPY --from=rust-builder /out/usr/ /usr/")
        self.assertLess(copy, text.index("bash /tmp/build/automation/55-native-build.sh --toolchain"))
        self.assertLess(copy, text.index("CTX=/tmp/build /tmp/build/automation/build.sh"))
        with open(SSOT, "rb") as stream:
            native = tomllib.load(stream)["build"]["native"]
        self.assertIn("mios-toml-get", native["categories"]["cli"]["binaries"])

    def test_early_consumers_do_not_interpret_the_getter_as_python(self):
        consumers = [
            "automation/49-cosign-policy.sh", "automation/55-native-build.sh",
            "automation/58-gnome-remote-desktop.sh", "automation/59-tools.sh",
            "automation/64-bake-fan-control.sh", "automation/71-bake-rdp-server.sh",
            "automation/72-hermes-agent.sh", ".devcontainer/cloud-shell/bootstrap.sh",
            ".devcontainer/cloud-shell/claude-code-cloud.sh", "tools/fetch-image-facts.sh",
            "tools/mirror-machine-os.sh",
        ]
        for relative in consumers:
            with open(os.path.join(ROOT, relative), encoding="utf-8") as stream:
                text = stream.read()
            self.assertNotRegex(text, r'python3\s+["\'][^\n]*mios-toml-get', relative)

if __name__ == "__main__":
    unittest.main()
