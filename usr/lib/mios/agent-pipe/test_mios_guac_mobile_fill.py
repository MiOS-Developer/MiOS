# AI-hint: Regression for the reference-only B550 mobile-fill viewer patch (tools/patches/portal/b550-installed-mobile-fill-20261208.patch): runs its coverFit geometry in node against portrait and landscape phones and proves it covers the screen without stretching, stays within the output cap, and maps the screen centre to the desktop centre. Skips when node is absent.
# AI-related: tools/patches/portal/b550-installed-mobile-fill-20261208.patch, usr/lib/mios/agent-pipe/test_mios_portal_ios_viewer.py
# AI-doc: tools/patches/portal/README.md
"""Exercise the exact staged mobile-fill geometry without a live desktop."""
from pathlib import Path
import re
import unittest

from test_mios_portal_ios_viewer import _PATCH, _js_fragments, _post_lines, _run_node

PATCH = Path(_PATCH).with_name("b550-installed-mobile-fill-20261208.patch")


class MobileFillTest(unittest.TestCase):
    def test_screen_is_covered_without_stretching_or_output_cap_bypass(self):
        post = "\n".join(_post_lines(PATCH))
        helper = re.search(r"function coverFit\([^\n]*?\n.*?\n}", post, re.S).group()
        fit, _, _ = _js_fragments(_PATCH)
        script = fit + "\n" + helper + r"""
const cases = [[390,844,3,840,1818,1024,1800],[844,390,3,840,1818,1024,1800]];
const out = cases.map(([w,h,dpr,capW,capH,rw,rh]) => {
  const f = coverFit(w,h,dpr,capW,capH,rw,rh);
  return [f, mapPoint(f,w/2,h/2,rw,rh)];
});
console.log(JSON.stringify(out));
"""
        result = _run_node(script, "{}")
        if result is None:
            self.skipTest("Node is required")
        for (w, h), (fit, point) in zip([(390, 844), (844, 390)], result, strict=True):
            self.assertGreaterEqual(fit["width"] * fit["scale"] + 1e-9, w)
            self.assertGreaterEqual(fit["height"] * fit["scale"] + 1e-9, h)
            self.assertTrue(fit["left"] < 0 or fit["top"] < 0)
            self.assertAlmostEqual(fit["left"] * 2 + fit["width"] * fit["scale"], w)
            self.assertAlmostEqual(fit["top"] * 2 + fit["height"] * fit["scale"], h)
            self.assertLessEqual(fit["pixels"][0], 840)
            self.assertLessEqual(fit["pixels"][1], 1818)
            self.assertEqual(point, {"x": 512, "y": 900})
        self.assertIn('var fitMode="fit";', post)
        self.assertIn('canFill=remoteW>0&&remoteH>0', post)
        self.assertIn('fitButton.disabled=!canFill', post)
        self.assertIn('Show whole desktop', post)


if __name__ == "__main__":
    unittest.main()
