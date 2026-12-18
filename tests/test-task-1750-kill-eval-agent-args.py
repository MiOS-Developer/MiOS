#!/usr/bin/env python3
"""Task 1750: no shell eval on agent-derived args in mios-launch / mios-window."""
import re, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = ["usr/libexec/mios/mios-launch", "usr/libexec/mios/mios-window"]
EVAL = re.compile(r'(^|[;&|(]\s*|\b(?:then|do|else)\s+|\bexec\s+|\bbuiltin\s+)eval\s+\S')


def eval_sites(text):
    out = []
    for n, line in enumerate(text.splitlines(), 1):
        code = line.strip()
        if code.startswith("#"):
            continue
        if EVAL.search(code):
            out.append(n)
    return out


class NoEvalOnArgs(unittest.TestCase):
    def test_launchers_have_no_eval(self):
        for f in FILES:
            self.assertEqual(eval_sites((ROOT / f).read_text()), [], f)

    def test_launch_uses_shlex_argv_exec(self):
        t = (ROOT / FILES[0]).read_text()
        self.assertIn('"${_launch_arr[@]}" "$@"', t)

    def test_detector_flags_planted_eval(self):
        for bad in ('eval exec "$_hit_cmd" "$@"', 'x=1; eval "$a"',
                    'builtin eval "$a"', 'if y; then eval "$(py)"; fi'):
            self.assertTrue(eval_sites(bad), bad)
        for ok in ('# eval "$a"', 'hyprctl eval "x"', 'echo evaluate'):
            self.assertFalse(eval_sites(ok), ok)

    def test_law_registered(self):
        laws = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["laws"]["laws"]
        row = [l for l in laws if l["slug"] == "NO-EVAL-ON-AGENT-ARGS"]
        self.assertEqual(len(row), 1)
        self.assertIn("check_no_eval_on_args", row[0]["enforced_by"])
        self.assertEqual(len({l["id"] for l in laws}), len(laws))


if __name__ == "__main__":
    unittest.main()
