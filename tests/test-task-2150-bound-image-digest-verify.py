#!/usr/bin/env python3
"""task_2150: firstboot pulls bound images by bake-recorded digest; mismatch aborts; flag off = tag pull."""
import importlib.machinery, importlib.util, os, pathlib, stat, sys, tempfile, types, unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "usr/libexec/mios/mios-bound-images-firstboot"
GOOD = "sha256:" + "a" * 64
BAD = "sha256:" + "b" * 64
STUB = """#!/bin/sh
echo "$@" >> "$STUB_LOG"
case "$1 $2" in
  "image exists") [ -f "$STUB_DIR/present" ] && grep -q . "$STUB_DIR/present" && exit 0; exit 1;;
  "image inspect") echo "$STUB_DIGEST"; exit 0;;
  "pull "*) : > "$STUB_DIR/present"; echo present >> "$STUB_DIR/present"; exit 0;;
esac
exit 0
"""


def run(pin, inspect_digest, tsv_digest=GOOD):
    tmp = pathlib.Path(tempfile.mkdtemp())
    (tmp / "podman").write_text(STUB)
    (tmp / "podman").chmod(0o755)
    tsv = tmp / "b.tsv"
    tsv.write_text("image\tdigest\tgroup\nghcr.io/x/vllm:latest\t%s\twhale\n" % tsv_digest)
    pol = tmp / "policy.json"
    pol.write_text("{}")
    env = {"PATH": f"{tmp}:{os.environ['PATH']}", "STUB_LOG": str(tmp / "log"), "STUB_DIR": str(tmp),
           "STUB_DIGEST": inspect_digest, "MIOS_BOUND_IMAGES_TSV": str(tsv), "MIOS_CONTAINERS_POLICY": str(pol)}
    old = {k: os.environ.get(k) for k in env}
    os.environ.update(env)
    fake = types.ModuleType("mios_toml")
    fake.load_merged = lambda: {"ai": {"firstboot_pulls": True, "firstboot_bound_images": [{"image": "ghcr.io/x/vllm:latest"}]},
                                "security": {"sigstore": {"firstboot_digest_pin": pin}}}
    sys.modules["mios_toml"] = fake
    try:
        loader = importlib.machinery.SourceFileLoader("fb2150", str(SCRIPT))
        mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("fb2150", loader))
        loader.exec_module(mod)
        mod.SENTINEL = tmp / "sentinel"
        mod.provision()
        sentinel = mod.SENTINEL.exists()
    finally:
        sys.modules.pop("mios_toml", None)
        for k, v in old.items():
            os.environ.pop(k, None) if v is None else os.environ.__setitem__(k, v)
    return (tmp / "log").read_text().splitlines(), sentinel


class T(unittest.TestCase):
    def test_pinned_pull_with_policy(self):
        log, done = run(True, GOOD)
        pull = [l for l in log if l.startswith("pull")]
        self.assertEqual(pull, [f"pull --signature-policy {pathlib.Path(pull[0].split()[2])} ghcr.io/x/vllm@{GOOD}"])
        self.assertTrue(done)

    def test_mismatch_aborts(self):
        log, done = run(True, BAD)
        self.assertFalse(done)
        self.assertTrue(any(l.startswith("rmi") for l in log))
        self.assertFalse(any(l.startswith("tag") for l in log))

    def test_flag_off_tag_pull(self):
        log, done = run(False, BAD)
        self.assertIn("pull ghcr.io/x/vllm:latest", log)
        self.assertTrue(done)

    def test_unrecorded_digest_degrades_open(self):
        log, done = run(True, BAD, tsv_digest="local")
        self.assertIn("pull ghcr.io/x/vllm:latest", log)
        self.assertTrue(done)


if __name__ == "__main__":
    unittest.main()
