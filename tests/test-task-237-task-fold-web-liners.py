#!/usr/bin/env python3
"""task_237: the web one-liners (irm|iex and curl|sh) share one SSOT front door, [bootstrap.entry]."""
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent


def entry(text=None):
    data = tomllib.loads(text if text is not None else (ROOT / "usr/share/mios/mios.toml").read_text())
    return data.get("bootstrap", {}).get("entry")


def problems(e):
    """Return a list of contract violations for an entry table (empty = valid)."""
    if not isinstance(e, dict):
        return ["missing [bootstrap.entry]"]
    out = []
    if not e.get("raw_base", "").startswith("https://"):
        out.append("raw_base not https")
    if e.get("default_verb") not in e.get("verbs", []):
        out.append("default_verb not in verbs")
    if e.get("windows_door") == e.get("posix_door") or not e.get("windows_door") or not e.get("posix_door"):
        out.append("doors must be two distinct paths")
    if not any("{url}" in a for a in e.get("wsl_handoff", [])) or e.get("wsl_handoff", [""])[0] != "wsl":
        out.append("wsl_handoff must run wsl with {url}")
    h = e.get("windows_handoff", [])
    if not h or h[0] not in ("pwsh", "powershell.exe") or not any("{url}" in a for a in h):
        out.append("windows_handoff must run pwsh/powershell.exe with {url}")
    if not e.get("windows_actions"):
        out.append("no windows_actions")
    for s in ("Get-MiOS.ps1", "bootstrap.ps1", "install.ps1", "bootstrap.sh"):
        if s not in e.get("shims", []):
            out.append("shim missing: " + s)
    return out


class Entry(unittest.TestCase):
    def test_ssot_entry_valid(self):
        self.assertEqual(problems(entry()), [])

    def test_doors_resolve_to_same_verb(self):
        e = entry()
        render = lambda door: f'{e["command"]} {e["default_verb"]}'
        self.assertEqual(render(e["windows_door"]), render(e["posix_door"]))

    def test_handoffs_render(self):
        e = entry()
        url = e["raw_base"] + "/" + e["posix_door"]
        cmd = [a.format(url=url, verb="install") for a in e["wsl_handoff"]]
        self.assertIn("curl -fsSL " + url, cmd[-1])
        w = [a.format(url=e["raw_base"] + "/" + e["windows_door"], verb="install", action=e["windows_actions"][0])
             for a in e["windows_handoff"]]
        self.assertIn("hyperv-vm-create", w[-1])

    def test_negative_cases(self):
        self.assertTrue(problems(None))
        good = entry()
        for key, bad in (("default_verb", "nope"), ("posix_door", good["windows_door"]),
                         ("wsl_handoff", ["sh", "-c", "x"]), ("windows_handoff", ["bash", "{url}"]),
                         ("shims", ["Get-MiOS.ps1"]), ("raw_base", "http://x")):
            with self.subTest(key=key):
                self.assertTrue(problems({**good, key: bad}))


if __name__ == "__main__":
    unittest.main()
