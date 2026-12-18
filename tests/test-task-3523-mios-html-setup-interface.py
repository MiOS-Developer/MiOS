# AI-hint: Task 3523 (M4, SC-4): mios.html shows essentials first and each group's other tables under "Admin settings" / "Extras" from the per-path levels of [settings_page].levels, names the tier a save goes to ([settings_page].tiers, never the vendor file), and a no-op save changes zero keys. Runs the page's own TypeScript in node.
# AI-related: /usr/share/mios/mios.toml, /usr/lib/mios/ts/portal/settings.ts, /tests/settings_page.py
"""Run as `python3 tests/test-task-3523-mios-html-setup-interface.py`; skips where node is missing."""
import os
import sys
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from settings_page import ROOT, run_node  # noqa: E402

VENDOR = os.path.join(ROOT, "usr/share/mios/mios.toml")


def vendor():
    with open(VENDOR, "rb") as fh:
        return tomllib.load(fh)


def flat(v, path=""):
    if isinstance(v, dict):
        for k, x in v.items():
            yield from flat(x, path + "." + k if path else k)
    else:
        yield path, v


def changed(a, b):
    """Dotted keys whose values differ between two parsed files."""
    fa, fb = dict(flat(a)), dict(flat(b))
    return sorted(k for k in set(fa) | set(fb) if fa.get(k) != fb.get(k))


def problems(sp, doc):
    """What is wrong with a [settings_page] levels/tiers declaration."""
    out = []
    lv, hosts = sp.get("levels", {}), sp.get("tiers", {}).get("host", [])
    for level in ("admin", "extras"):
        for p in lv.get(level, []):
            if not isinstance(doc.get(p.split(".")[0]), dict):
                out.append(f"{level}: {p} is not a table")
    for p in set(lv.get("admin", [])) & set(lv.get("extras", [])):
        out.append(f"{p} is both admin and extras")
    for p in hosts:
        if p.split(".")[0] in ("usr", "vendor") or p.startswith("/usr"):
            out.append(f"tier: {p} writes the vendor file")
    if set(sp.get("tiers", {})) - {"host"}:
        out.append("tier: only host is declared; the rest is user")
    return out


class SetupInterface(unittest.TestCase):
    def test_declaration_is_valid(self):
        doc = vendor()
        sp = doc["settings_page"]
        self.assertTrue(sp["levels"]["admin"] and sp["levels"]["extras"] and sp["tiers"]["host"])
        self.assertEqual(problems(sp, doc), [])

    def test_declaration_negatives(self):
        doc = vendor()
        sp = dict(doc["settings_page"])
        sp["levels"] = {"admin": ["no_such_table"], "extras": ["ports"]}
        self.assertIn("admin: no_such_table is not a table", problems(sp, doc))
        sp["levels"] = {"admin": ["ports"], "extras": ["ports"]}
        self.assertIn("ports is both admin and extras", problems(sp, doc))
        sp["tiers"] = {"host": ["/usr/share/mios"], "vendor": ["ports"]}
        self.assertEqual(len(problems(sp, doc)), 3)

    def test_levels_and_tiers_resolve(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
const P = (s) => settings.splitPath(s);
out({ admin: settings.levelOf(m, P("uki.cmdline")), extras: settings.levelOf(m, P("mons")), common: settings.levelOf(m, P("identity.hostname")),
  host: settings.tierOf(m, P("ports.searxng")), user: settings.tierOf(m, P("colors.bg")), alike: settings.tierOf(m, P("portsfoo.x")) });
""")
        self.assertEqual(got, {"admin": "admin", "extras": "extras", "common": "common", "host": "host", "user": "user", "alike": "user"})

    def test_group_page_folds_admin_and_extras(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
const g = (id) => settings.settingsPage(m, "#", id, "", -1);
out({ prot: g("protection"), look: g("look") });
""")
        prot, look = got["prot"], got["look"]
        fold = prot.index("Admin settings")
        self.assertLess(prot.index("Security"), fold)  # the common table is open, above the fold
        self.assertGreater(prot.index("uki"), fold)  # uki is admin
        self.assertIn("<details", prot[fold - 80:fold])
        self.assertNotIn("Admin settings", look)
        self.assertIn("Extras", look)

    def test_noop_save_changes_zero_keys(self):
        got = run_node(r"""
out({ same: toml.editToml(shipped, []) === shipped, host: settings.tierOf(settings.makeModel(shipped, toml.parseToml(shipped), null), settings.splitPath("ports.searxng")),
  edited: toml.editToml(shipped, [{ path: ["ports", "searxng"], value: new toml.TomlNum("8801") }]) });
""")
        self.assertTrue(got["same"])
        self.assertEqual(got["host"], "host")
        with open(VENDOR, encoding="utf-8") as fh:
            before = tomllib.loads(fh.read())
        after = tomllib.loads(got["edited"])
        self.assertEqual(changed(before, after), ["ports.searxng"])
        self.assertEqual(after["ports"]["searxng"], 8801)

    def test_lossy_serializer_is_caught(self):
        """The negative control: stripping '#...' from strings (colors.bg) must show as a changed key."""
        before = vendor()

        def strip(v):
            if isinstance(v, dict):
                return {k: strip(x) for k, x in v.items()}
            return v.split("#")[0] if isinstance(v, str) else v

        bad = changed(before, strip(before))
        self.assertTrue(any(k.startswith("colors.") for k in bad), bad[:5])
        self.assertEqual(changed(before, before), [])


if __name__ == "__main__":
    unittest.main()
