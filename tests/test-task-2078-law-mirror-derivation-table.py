#!/usr/bin/env python3
# AI-hint: Law-15 parity: mios-bootstrap's entrypoints carry only the literals [bootstrap.entrypoints] declares.
# AI-related: usr/share/mios/mios.toml, tests/test-bootstrap-sync-parity.py
"""Stdlib unittest. Bootstrap checkout: $MIOS_BOOTSTRAP_CHECKOUT, else /opt/mios-bootstrap; skipped if absent."""
import os, re, tempfile, tomllib, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
BOOT = os.environ.get("MIOS_BOOTSTRAP_CHECKOUT", "/opt/mios-bootstrap")


def table():
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
        return tomllib.load(f)["bootstrap"]["entrypoints"]


def audit(sh, ps1, t):
    """Return a list of problems in the two entrypoint texts."""
    bad = []
    if t["raw_install_url"] not in sh:
        bad.append("bootstrap.sh lacks SSOT raw_install_url")
    if t["raw_getmios_url"] not in ps1:
        bad.append("bootstrap.ps1 lacks SSOT raw_getmios_url")
    for name, text in (("sh", sh), ("ps1", ps1)):
        for u in re.findall(r"https?://[^\s\"')]+", text):
            if u not in (t["raw_install_url"], t["raw_getmios_url"]):
                bad.append(f"{name}: undeclared URL {u}")
        for m in re.finditer(r"\$\{?(?:env:)?(MIOS_[A-Z0-9_]+)", text):
            k = m.group(1)
            line = text[text.rfind("\n", 0, m.start()) + 1: text.find("\n", m.end())]
            if k not in t["guarded_env_keys"]:
                bad.append(f"{name}: undeclared key {k}")
            elif name == "sh" and ":-" not in line:
                bad.append(f"{name}: unguarded {k}")
    return bad


class T(unittest.TestCase):
    def test_table_declared(self):
        t = table()
        self.assertTrue(t["raw_install_url"].startswith("https://"))
        self.assertTrue(t["guarded_env_keys"])

    @unittest.skipUnless(os.path.isfile(os.path.join(BOOT, "bootstrap.sh")), "no bootstrap checkout")
    def test_real_entrypoints(self):
        rd = lambda n: open(os.path.join(BOOT, n), encoding="utf-8").read()
        self.assertEqual(audit(rd("bootstrap.sh"), rd("bootstrap.ps1"), table()), [])

    def test_negative_cases(self):
        t = table()
        sh = f'x="${{MIOS_BOOTSTRAP_REPO:-}}"\ncurl {t["raw_install_url"]}\n'
        ps = f'$e=$env:MIOS_AGREEMENT_BANNER\n"{t["raw_getmios_url"]}"\n'
        self.assertEqual(audit(sh, ps, t), [])
        self.assertTrue(audit(sh.replace(":-", ""), ps, t))                 # unguarded key
        self.assertTrue(audit(sh + "echo $MIOS_RETIRED_KEY\n", ps, t))       # undeclared key
        self.assertTrue(audit(sh + "curl https://example.invalid/x\n", ps, t))  # stray literal
        self.assertTrue(audit("", ps, t))                                    # missing SSOT url


if __name__ == "__main__":
    unittest.main()
