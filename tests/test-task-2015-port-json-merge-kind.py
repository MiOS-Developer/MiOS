#!/usr/bin/env python3
# AI-hint: Gate for the Rust json-merge kind (dotfiles/json_merge.rs): compiled standalone, it matches the python reference and the committed fixtures, keeps foreign schemes, and refuses an unparseable base with exit 2.
# AI-related: src/mios-rs/miosd/src/dotfiles/json_merge.rs, usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/fixtures/windows-terminal-settings.base.json
# AI-functions: build, run_merge, python_reference, TestJsonMergeRust
import importlib.machinery, importlib.util, json, os, re, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MERGE_RS = ROOT / "src/mios-rs/miosd/src/dotfiles/json_merge.rs"
RENDER = ROOT / "usr/libexec/mios/mios-dotfiles-render"
FIX = ROOT / "usr/share/mios/theme/fixtures"


def _pick_rustc():
    """MIOS_RUSTC, else the first rustc that runs: a rustup shim needs a writable toolchain home, so fall back to the distro one."""
    if os.environ.get("MIOS_RUSTC"):
        return os.environ["MIOS_RUSTC"]
    for c in (shutil.which("rustc"), "/usr/bin/rustc"):
        if c and subprocess.run([c, "--version"], capture_output=True).returncode == 0:
            return c
    return "rustc"


RUSTC = _pick_rustc()
HARNESS = '''#[path = "%s"] mod merge;
use std::io::Write;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let owned = std::fs::read_to_string(&a[1]).unwrap();
    let base = std::fs::read_to_string(&a[2]).unwrap();
    match merge::json_merge(&owned, &base) {
        Ok(s) => { std::io::stdout().write_all(s.as_bytes()).unwrap(); }
        Err(e) => { eprintln!("{e}"); std::process::exit(e.exit); }
    }
}
'''
_state = {}


def build():
    if "bin" in _state:
        return _state["bin"]
    d = Path(tempfile.mkdtemp(prefix="mios-json-merge-"))
    (d / "main.rs").write_text(HARNESS % MERGE_RS)
    p = subprocess.run([RUSTC, "--edition", "2021", "-O", "-A", "warnings", "-o", str(d / "jm"), str(d / "main.rs")],
                       capture_output=True, text=True)
    if p.returncode:
        raise AssertionError("merge.rs does not compile standalone:\n" + p.stderr)
    _state["dir"], _state["bin"] = d, d / "jm"
    return _state["bin"]


def run_merge(owned, base):
    d = _state["dir"]
    (d / "owned.json").write_text(owned, encoding="utf-8")
    (d / "base.json").write_text(base, encoding="utf-8")
    return subprocess.run([str(_state["bin"]), str(d / "owned.json"), str(d / "base.json")],
                          capture_output=True, text=True, encoding="utf-8")


def python_reference():
    """The retired-path python reference module and the real rendered owned subtrees."""
    if str(RENDER.parent) not in sys.path:
        sys.path.insert(0, str(RENDER.parent))  # the renderer imports its sibling mios_cli scaffold
    loader = importlib.machinery.SourceFileLoader("dfr_ref", str(RENDER))
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("dfr_ref", loader))
    loader.exec_module(mod)
    return mod


def owned_subtrees(mod):
    cap = {}
    orig = mod._json_merge
    mod._json_merge = lambda o, b: (cap.__setitem__("o", o), cap.__setitem__("b", b), orig(o, b))[2]
    merged = mod.mios_toml.load_merged(mod.mios_toml.layer_paths())
    out = {}
    for name in ("vscode-colors", "windows-terminal"):
        mod._derive_json_merge(mod.SURFACES[name], merged)
        out[name] = (cap["o"], cap["b"])
    mod._json_merge = orig
    return out


def colorless(s):
    return re.sub(r"#[0-9A-Fa-f]{6,8}", "#", s)


class TestJsonMergeRust(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not MERGE_RS.is_file():
            raise AssertionError(f"{MERGE_RS.relative_to(ROOT)} is missing")
        build()
        os.environ["MIOS_THEME_ROOT"] = str(ROOT)
        cls.py = python_reference()
        cls.subtrees = owned_subtrees(cls.py)

    def test_matches_python_reference_byte_for_byte(self):
        for name, (owned, base) in self.subtrees.items():
            r = run_merge(owned, base)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, self.py._json_merge(owned, base), name)

    def test_matches_committed_expected_modulo_palette(self):
        # The committed expected files lag the live palette (pre-existing drift), so
        # colours are masked; structure, key order, indent and foreign keys must match.
        for name, fixture in (("vscode-colors", "vscode-settings"), ("windows-terminal", "windows-terminal-settings")):
            owned, base = self.subtrees[name]
            r = run_merge(owned, base)
            expected = (FIX / f"{fixture}.expected.json").read_text(encoding="utf-8")
            self.assertEqual(colorless(r.stdout), colorless(expected), name)

    def test_foreign_scheme_and_url_survive(self):
        r = run_merge(*self.subtrees["windows-terminal"])
        doc = json.loads(r.stdout)
        names = [s["name"] for s in doc["schemes"]]
        self.assertIn("Campbell", names)
        self.assertEqual(names.count("MiOS"), 1)
        self.assertEqual(doc["$help"], "https://aka.ms/terminal-documentation")

    def test_unparseable_base_refused_exit_2(self):
        r = run_merge('{"a": 1}', '{"schemes": [')
        self.assertEqual(r.returncode, 2)
        self.assertEqual(r.stdout, "")
        self.assertIn("REFUSED", r.stderr)

    def test_unparseable_owned_exit_3(self):
        self.assertEqual(run_merge('{"a": ', '{}').returncode, 3)

    def test_schemes_never_replaced_wholesale(self):
        r = run_merge('{"schemes": [{"name": "MiOS", "x": 1}]}',
                      '{"schemes": [{"name": "Mine"}, {"name": "Other"}]}')
        self.assertEqual([s["name"] for s in json.loads(r.stdout)["schemes"]], ["Mine", "Other", "MiOS"])

    def test_non_keyed_array_replaced_and_foreign_order_kept(self):
        r = run_merge('{"list": [1]}', '{"z": 1, "list": [1, 2], "a": 2.50}')
        self.assertEqual(r.stdout, '{\n  "z": 1,\n  "list": [\n    1\n  ],\n  "a": 2.50\n}\n')


if __name__ == "__main__":
    unittest.main()
