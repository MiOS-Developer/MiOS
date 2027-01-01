#!/usr/bin/env python3
# AI-hint: Checks the compositor patch that stops a crash when a monitor is unplugged: the colour capability checks must not read an output that is gone.
# AI-related: usr/share/mios/hyprland/patches/hyprland-auto-hdr-disconnect.patch, usr/share/mios/mios.toml [desktop.hyprland.compositor]
"""An unplugged monitor has no output; asking it for HDR must answer no instead of crashing."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "usr/share/mios/hyprland/patches/hyprland-auto-hdr-disconnect.patch"
LINES = (ROOT / NAME).read_text(encoding="utf-8").splitlines()


def returned(sign: str) -> list[str]:
    """The two default-case expressions before ('-') or after ('+') the patch."""
    found = [l[1:].split("default: return ", 1)[1].rstrip(";") for l in LINES if l.startswith(sign) and "default: return " in l]
    assert len(found) == 2, found
    return found


def survives(wide: str, hdr: str) -> bool:
    code = f"""#include <memory>
#include <optional>
struct Meta {{ bool supportsPQ; }};
struct Edid {{ bool supportsBT2020; std::optional<Meta> hdrMetadata; }};
struct Output {{ Edid parsedEDID; }};
std::shared_ptr<Output> m_output;
__attribute__((noinline)) bool wide() {{ return {wide}; }}
__attribute__((noinline)) bool hdr() {{ return {hdr}; }}
int main() {{
    m_output = std::make_shared<Output>(Output{{{{true, Meta{{true}}}}}});
    if (!wide() || !hdr()) return 1;
    m_output->parsedEDID.hdrMetadata.reset();
    if (hdr()) return 2;
    m_output.reset();
    return wide() || hdr() ? 3 : 0;
}}
"""
    with tempfile.TemporaryDirectory() as tmp:
        (Path(tmp) / "t.cpp").write_text(code)
        subprocess.run(["g++", "-std=c++20", "-O0", "-o", f"{tmp}/t", f"{tmp}/t.cpp"], check=True)
        return subprocess.run([f"{tmp}/t"], stderr=subprocess.DEVNULL, check=False).returncode == 0


class AutoHdrDisconnect(unittest.TestCase):
    def test_registered_after_the_other_compositor_patches(self):
        toml = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.assertEqual(toml["desktop"]["hyprland"]["compositor"]["patches"][-1], NAME)

    def test_the_description_is_refused_before_anything_reads_the_output(self):
        self.assertTrue(any(l.startswith("+    if (!m_output || !*PAUTOHDR || !supportsHDR()") for l in LINES))

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_a_missing_output_answers_no_and_the_old_code_crashes(self):
        self.assertTrue(survives(*returned("+")))
        self.assertFalse(survives(*returned("-")))


if __name__ == "__main__":
    unittest.main()
