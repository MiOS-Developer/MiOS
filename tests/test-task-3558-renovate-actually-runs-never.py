#!/usr/bin/env python3
"""Task 3558: Renovate config contract (best-practices, no docker:pinDigests,
action-digest pinning, no global automerge, cosign/syft/oras majors never
auto-merge), GitHub Actions SHA pinning across .github/workflows/*.yml, and
the rust builder base coming from the SSOT."""
import json
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*([^\s#]+)")
PINNED_SHA_RE = re.compile(r"^[^@]+@[0-9a-f]{40}$")


def load():
    return json.loads((ROOT / "renovate.json").read_text())


def blocks_majors(cfg, tool):
    """True when a rule matching `tool` majors sets automerge false and no later rule re-enables it."""
    state = None
    for r in cfg.get("packageRules", []):
        names = r.get("matchPackageNames", [])
        if "major" in r.get("matchUpdateTypes", []) and any(tool in n for n in names):
            state = r.get("automerge", state)
    return state is False


def pins_actions(cfg):
    """True when a github-actions rule enables pinDigests and no later rule disables it."""
    state = None
    for r in cfg.get("packageRules", []):
        if "github-actions" in r.get("matchManagers", []) and "pinDigests" in r:
            state = r["pinDigests"]
    return state is True


def check_cfg(cfg):
    errs = []
    ext = cfg.get("extends", [])
    ignored = cfg.get("ignorePresets", [])
    if "config:best-practices" not in ext:
        errs.append("missing config:best-practices")
    if "docker:pinDigests" in ext:
        errs.append("docker:pinDigests present")
    if "docker:pinDigests" not in ignored:
        errs.append("docker:pinDigests not ignored from config:best-practices")
    if not pins_actions(cfg):
        errs.append("github-actions pinDigests not enabled")
    if cfg.get("automerge") is True:
        errs.append("global automerge true")
    for t in ("cosign", "syft", "oras"):
        if not blocks_majors(cfg, t):
            errs.append(f"{t} major not blocked")
    return errs


def unpinned_action_uses(text, label="<inline>"):
    """Return every external `uses:` line lacking a 40-hex commit SHA."""
    errs = []
    for lineno, line in enumerate(text.splitlines(), 1):
        m = USES_RE.match(line)
        if not m:
            continue
        ref = m.group(1).strip("'\"")
        if ref.startswith("./") or ref.startswith("docker://"):
            continue
        if not PINNED_SHA_RE.match(ref):
            errs.append(f"{label}:{lineno}: unpinned action {ref}")
    return errs


class RenovateConfig(unittest.TestCase):
    def test_repo_config_clean(self):
        self.assertEqual(check_cfg(load()), [])

    def test_negative_global_automerge(self):
        c = load()
        c["automerge"] = True
        self.assertIn("global automerge true", check_cfg(c))

    def test_negative_cosign_syft_oras_automerge(self):
        for tool in ("cosign", "syft", "oras"):
            c = load()
            for r in c["packageRules"]:
                if any(tool in n for n in r.get("matchPackageNames", [])):
                    r["automerge"] = True
            self.assertIn(f"{tool} major not blocked", check_cfg(c))

    def test_negative_pindigests_preset(self):
        c = load()
        c["extends"].append("docker:pinDigests")
        self.assertIn("docker:pinDigests present", check_cfg(c))

    def test_negative_missing_ignore_docker_pindigests(self):
        c = load()
        c["ignorePresets"] = []
        self.assertIn("docker:pinDigests not ignored from config:best-practices", check_cfg(c))

    def test_negative_missing_action_digest_pinning(self):
        c = load()
        for r in c["packageRules"]:
            if "github-actions" in r.get("matchManagers", []) and "pinDigests" in r:
                r["pinDigests"] = False
        self.assertIn("github-actions pinDigests not enabled", check_cfg(c))


class WorkflowActionPinning(unittest.TestCase):
    def test_all_github_workflows_pinned_by_full_sha(self):
        wf_dir = ROOT / ".github" / "workflows"
        workflows = sorted(list(wf_dir.glob("*.yml")) + list(wf_dir.glob("*.yaml")))
        self.assertTrue(workflows, "no workflow files found under .github/workflows")
        errs = []
        for wf in workflows:
            errs.extend(unpinned_action_uses(wf.read_text(encoding="utf-8"), wf.name))
        self.assertEqual(errs, [])

    def test_negative_unpinned_main_and_tags_rejected(self):
        sample = (
            "steps:\n"
            "  - uses: ./local-action\n"
            "  - uses: jlumbroso/free-disk-space@main\n"
            "  - uses: actions/checkout@v4\n"
            "  - uses: actions/checkout@11d5960\n"
            "  - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4\n"
        )
        errs = unpinned_action_uses(sample, "sample.yml")
        self.assertEqual(len(errs), 3, errs)
        self.assertTrue(any("jlumbroso/free-disk-space@main" in e for e in errs))
        self.assertTrue(any("actions/checkout@v4" in e for e in errs))
        self.assertTrue(any("actions/checkout@11d5960" in e for e in errs))


class BuilderFromSsot(unittest.TestCase):
    def test_rust_builder_in_ssot_and_used(self):
        toml = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertTrue(toml["image"]["rust_builder"].startswith("docker.io/library/rust:"))
        cf = (ROOT / "Containerfile").read_text()
        self.assertRegex(cf, r"(?m)^FROM \$\{RUST_BUILDER_IMAGE\} AS rust-builder$")
        self.assertIsNone(re.search(r"(?m)^FROM \S*rust:\S+ AS", cf))


if __name__ == "__main__":
    unittest.main()
