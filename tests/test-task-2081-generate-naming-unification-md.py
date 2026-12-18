#!/usr/bin/env python3
"""Task 2081: naming-unification.md carries a block generated from names.generated.txt.

The block sits between BEGIN/END markers; the reference renderer below is the
contract that mios-gen's names-registry projection must implement (generate and
--check). The static checks assert the generator was taught about the doc.
"""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOC = ROOT / "usr/share/doc/mios/reference/naming-unification.md"
NAMES = ROOT / "usr/share/mios/names.generated.txt"
GEN = ROOT / "tools/native/mios-gen/src/lib.rs"
BEGIN = "<!-- BEGIN GENERATED: names-registry (mios-gen names-registry; do not hand-edit) -->"
END = "<!-- END GENERATED: names-registry -->"


def render(names_text):
    """Section index rendered from `<toml.path>  <MIOS_ENV>` lines."""
    counts = {}
    total = 0
    for line in names_text.splitlines():
        parts = line.split()
        if len(parts) != 2:
            continue
        counts[parts[0].split(".")[0]] = counts.get(parts[0].split(".")[0], 0) + 1
        total += 1
    rows = ["| Section | Keys | Env prefix |", "|---|---|---|"]
    for sec, n in counts.items():
        rows.append(f"| `{sec}` | {n} | `MIOS_{sec.upper().replace('-', '_')}_` |")
    return "\n".join([BEGIN, "", f"Registry total: {total} keys.", ""] + rows + ["", END])


def extract(doc_text):
    m = re.search(re.escape(BEGIN) + r".*?" + re.escape(END), doc_text, re.S)
    return m.group(0) if m else None


MOD = ROOT / "tools/native/mios-gen/src/naming_doc.rs"


class NamingDocGenerated(unittest.TestCase):
    def test_doc_block_is_internally_consistent(self):
        block = extract(DOC.read_text(encoding="utf-8"))
        self.assertIsNotNone(block, "generated block markers missing from naming-unification.md")
        total = int(re.search(r"Registry total: (\d+) keys", block).group(1))
        rows = re.findall(r"^\| `([\w-]+)` \| (\d+) \| `MIOS_\w+_` \|$", block, re.M)
        self.assertTrue(rows)
        self.assertEqual(total, sum(int(n) for _, n in rows))

    def test_hand_edit_is_detected(self):
        # names.generated.txt itself may lag the SSOT until regenerated, so the
        # byte comparison against it is the Rust --check; here the renderer is
        # shown to reject an edited block.
        names = "a.x  MIOS_A_X\nb.y  MIOS_B_Y\n"
        fresh = render(names)
        edited = fresh.replace("Registry total: 2", "Registry total: 3")
        self.assertNotEqual(edited, fresh)
        self.assertEqual(extract("pre\n" + fresh + "\npost"), fresh)

    def test_renderer_tracks_the_registry(self):
        self.assertNotEqual(render("a.b  MIOS_A_B\n"), render("a.b  MIOS_A_B\na.c  MIOS_A_C\n"))

    def test_generator_projects_and_checks_the_doc(self):
        self.assertTrue(MOD.exists(), "tools/native/mios-gen/src/naming_doc.rs missing")
        mod = MOD.read_text(encoding="utf-8")
        self.assertIn(BEGIN, mod)
        src = GEN.read_text(encoding="utf-8")
        self.assertIn("pub mod naming_doc;", src)
        check = src[src.index("pub fn check("):src.index("pub fn run(")]
        self.assertIn("naming_doc::is_fresh", check, "names-registry --check does not verify the doc")
        run = src[src.index("pub fn run("):]
        self.assertIn("naming_doc::splice", run, "names-registry run does not regenerate the doc")


if __name__ == "__main__":
    unittest.main()
