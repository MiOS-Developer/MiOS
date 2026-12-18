#!/usr/bin/env python3
"""task_2120: the CI cosign pin in mios.toml must be a v2.x.y tag matching cosign_major."""
import re, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def check(sig):
    """Return a list of problems for a [security.sigstore] table."""
    rel = sig.get("ci_cosign_release")
    if not isinstance(rel, str):
        return ["ci_cosign_release missing"]
    m = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", rel)
    if not m:
        return [f"ci_cosign_release {rel!r} is not an exact vX.Y.Z tag"]
    if int(m[1]) != int(sig.get("cosign_major", 2)) or int(m[1]) >= 3:
        return [f"ci_cosign_release {rel} leaves the v2 legacy-attachment channel"]
    return []


def workflow_problems(text, pin):
    """Every cosign-installer step must carry cosign-release == pin."""
    blocks = re.split(r"(?m)^(?=\s*- name:)", text)
    steps = [b for b in blocks if "sigstore/cosign-installer" in b]
    if not steps:
        return ["no cosign-installer step"]
    out = []
    for b in steps:
        m = re.search(r"(?m)^\s*cosign-release:\s*(\S+)", b)
        if not m or m[1] != pin:
            out.append(f"installer step pinned to {m[1] if m else None}, want {pin}")
    return out


class T(unittest.TestCase):
    def test_workflows_pinned(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        pin = t["security"]["sigstore"]["ci_cosign_release"]
        for wf in sorted((ROOT / ".github/workflows").glob("*.yml")) + sorted((ROOT / ".forgejo/workflows").glob("*.yml")):
            txt = wf.read_text()
            if "cosign sign" in txt:
                self.assertEqual(workflow_problems(txt, pin), [], wf.name)

    def test_workflow_negatives(self):
        unpinned = "- name: x\n  uses: sigstore/cosign-installer@v3\n"
        self.assertTrue(workflow_problems(unpinned, "v2.6.4"))
        self.assertTrue(workflow_problems(unpinned + "  with:\n    cosign-release: v3.0.2\n", "v2.6.4"))
        self.assertTrue(workflow_problems("- name: y\n  run: true\n", "v2.6.4"))
        self.assertFalse(workflow_problems(unpinned + "  with:\n    cosign-release: v2.6.4\n", "v2.6.4"))

    def test_repo_pin(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertEqual(check(t["security"]["sigstore"]), [])

    def test_negatives(self):
        base = {"cosign_major": 2}
        for bad in (None, "v3.0.2", "v2", "latest", "v2.x"):
            sig = dict(base, **({} if bad is None else {"ci_cosign_release": bad}))
            self.assertTrue(check(sig), bad)
        self.assertFalse(check(dict(base, ci_cosign_release="v2.6.4")))


if __name__ == "__main__":
    sys.exit(unittest.main())
