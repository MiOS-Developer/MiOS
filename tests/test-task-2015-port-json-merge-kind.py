#!/usr/bin/env python3
# AI-hint: Gate for the Rust json-merge kind (dotfiles/json_merge.rs): compiled standalone, it matches what mios-dotfiles-render writes and the committed fixtures, keeps foreign schemes, and refuses an unparseable base with exit 2.
# AI-related: src/mios-rs/miosd/src/dotfiles/json_merge.rs, usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/fixtures/windows-terminal-settings.base.json
# AI-functions: build, run_merge, rendered, TestJsonMergeRust
import functools, json, os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MERGE_RS = ROOT / "src/mios-rs/miosd/src/dotfiles/json_merge.rs"
FIX = ROOT / "usr/share/mios/theme/fixtures"
BASES = {"vscode-colors": "vscode-settings", "windows-terminal": "windows-terminal-settings"}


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


@functools.cache
def rendered():
    """Per surface, from mios-dotfiles-render on a copy of the tree: the owned subtree, the base and the merged file."""
    with tempfile.TemporaryDirectory(prefix="mios-json-merge-tree-") as d:
        shutil.copytree(ROOT / "usr/share/mios/theme", Path(d, "usr/share/mios/theme"))
        settings = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
        for name in BASES:
            # The same template as a whole-file surface is the owned subtree before the merge.
            template = re.search(rf'(?m)^\[dotfiles\.registry\.{name}\]\ntemplate = "(.+)"$', settings).group(1)
            settings += f'\n[dotfiles.registry.owned-{name}]\ntemplate = "{template}"\ntarget = "owned-{name}"\n'
        Path(d, "usr/share/mios/mios.toml").write_text(settings, encoding="utf-8")

        def render(name):
            out = Path(d, "out-" + name)
            p = subprocess.run([str(ROOT / "tools/lib/miosd.sh"), "mios-dotfiles-render", "render", name, "--out", str(out)],
                               env={**os.environ, "MIOS_THEME_ROOT": d, "MIOS_TOML_ROOT": d},
                               capture_output=True, text=True)
            if p.returncode == 127:
                raise unittest.SkipTest(p.stderr.strip())
            if p.returncode:
                raise AssertionError(p.stderr)
            return out.read_text(encoding="utf-8")

        return {name: (render("owned-" + name), (FIX / f"{base}.base.json").read_text(encoding="utf-8"), render(name))
                for name, base in BASES.items()}


def colorless(s):
    return re.sub(r"#[0-9A-Fa-f]{6,8}", "#", s)


class TestJsonMergeRust(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not MERGE_RS.is_file():
            raise AssertionError(f"{MERGE_RS.relative_to(ROOT)} is missing")
        build()

    def test_matches_the_renderer_byte_for_byte(self):
        for name, (owned, base, merged) in rendered().items():
            r = run_merge(owned, base)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, merged, name)

    def test_matches_committed_expected_modulo_palette(self):
        # The committed expected files lag the live palette (pre-existing drift), so
        # colours are masked; structure, key order, indent and foreign keys must match.
        for name, fixture in BASES.items():
            owned, base, _ = rendered()[name]
            r = run_merge(owned, base)
            expected = (FIX / f"{fixture}.expected.json").read_text(encoding="utf-8")
            self.assertEqual(colorless(r.stdout), colorless(expected), name)

    def test_foreign_scheme_and_url_survive(self):
        r = run_merge(*rendered()["windows-terminal"][:2])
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
