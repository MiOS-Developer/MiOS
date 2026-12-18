#!/usr/bin/env python3
# AI-hint: task_2161 two-sided check: every cargo workspace pins rustfmt via rustfmt.toml
# matching the SSOT [ci.rust_fmt] edition, and CI runs cargo fmt --all --check per workspace.
# AI-related: usr/share/mios/mios.toml, tools/native/rustfmt.toml, src/mios-rs/rustfmt.toml
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load(path):
    return tomllib.loads(Path(path).read_text())


def problems(root, fmt, workflow_text):
    out = []
    for ws in fmt["workspaces"]:
        f = Path(root) / ws / "rustfmt.toml"
        if not f.is_file():
            out.append(f"{ws}: rustfmt.toml missing")
            continue
        if load(f).get("edition") != fmt["edition"]:
            out.append(f"{ws}: edition != SSOT")
        cargo = load(Path(root) / ws / "Cargo.toml")
        ed = cargo.get("workspace", {}).get("package", {}).get("edition")
        if ed and ed != fmt["edition"]:
            out.append(f"{ws}: Cargo edition differs")
        pat = r"cd (?:\.\./)*(?:\./)?" + re.escape(ws) + r"\n(?:.*\n)*?\s*cargo fmt --all --check"
        if not re.search(pat, workflow_text):
            out.append(f"{ws}: CI lacks cargo fmt --all --check")
    return out


class T(unittest.TestCase):
    def setUp(self):
        self.fmt = load(ROOT / "usr/share/mios/mios.toml")["ci"]["rust_fmt"]
        self.wf = (ROOT / ".github/workflows/mios-ci.yml").read_text()

    def test_clean(self):
        self.assertEqual(problems(ROOT, self.fmt, self.wf), [])

    def test_negative_missing_file(self):
        import tempfile, shutil
        with tempfile.TemporaryDirectory() as d:
            for ws in self.fmt["workspaces"]:
                (Path(d) / ws).mkdir(parents=True)
                shutil.copy(ROOT / ws / "Cargo.toml", Path(d) / ws / "Cargo.toml")
            self.assertEqual(len(problems(d, self.fmt, self.wf)), 2)
            (Path(d) / "tools/native/rustfmt.toml").write_text('edition = "2018"\n')
            self.assertTrue(any("edition" in p for p in problems(d, self.fmt, self.wf)))

    def test_negative_ci_step_removed(self):
        wf = self.wf.replace("cargo fmt --all --check", "true")
        self.assertTrue(any("CI lacks" in p for p in problems(ROOT, self.fmt, wf)))


if __name__ == "__main__":
    unittest.main()
