#!/usr/bin/env python3
"""task_3567: the Windows host is one DSC v3 document rendered from the SSOT.

Checks [windows.dsc] in mios.toml, that each Windows package ID is declared once,
renders the document, and exercises a model of `dsc config test` with a planted drift."""
import json, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"


def load():
    return tomllib.loads(SSOT.read_text(encoding="utf-8"))


def render(t):
    d = t["windows"]["dsc"]
    res = []
    for pkg in t["packages"]["windows"]["pkgs"]:
        res.append({"name": "pkg-" + pkg, "type": d["package_resource"],
                    "properties": {"id": pkg, "_exist": True}})
    for feat in t["bootstrap"]["prereqs"]["features"].values():
        if isinstance(feat, str):
            res.append({"name": "feat-" + feat, "type": d["feature_resource"],
                        "properties": {"featureName": feat, "_exist": True}})
    for r in d["registry"]:
        key, name, val = r.split("|")
        res.append({"name": "reg-" + name, "type": d["registry_resource"],
                    "properties": {"keyPath": key, "valueName": name, "valueData": {"DWord": int(val)}}})
    return {"$schema": d["schema"], "resources": res}


def dsc_test(doc, host):
    """Model of `dsc config test`: per-resource inDesiredState against host state."""
    out = []
    for r in doc["resources"]:
        out.append({"name": r["name"], "inDesiredState": host.get(r["name"]) == r["properties"]})
    return out


class Q12(unittest.TestCase):
    def test_dsc_table_declared(self):
        d = load().get("windows", {}).get("dsc", {})
        for k in ("enable", "schema", "document_path", "package_resource", "set_cmd", "test_cmd", "registry"):
            self.assertIn(k, d)
        self.assertIn("dsc config test", d["test_cmd"])
        self.assertIn("dsc config set", d["set_cmd"])

    def test_package_ids_declared_once(self):
        t = load()
        pkgs = {p.lower() for p in t["packages"]["windows"]["pkgs"]}
        self.assertEqual(len(pkgs), len(t["packages"]["windows"]["pkgs"]))
        dup = [k for k, v in t["bootstrap"]["prereqs"].items()
               if k.endswith("_pkg") and isinstance(v, str) and v.lower() in pkgs]
        self.assertEqual(dup, [], "IDs duplicated in [bootstrap.prereqs]")

    def test_one_document_covers_every_package(self):
        t = load()
        doc = render(t)
        ids = {r["properties"].get("id") for r in doc["resources"]}
        self.assertTrue(set(t["packages"]["windows"]["pkgs"]) <= ids)
        json.dumps(doc)

    def test_drift_gate(self):
        doc = render(load())
        host = {r["name"]: dict(r["properties"]) for r in doc["resources"]}
        self.assertTrue(all(x["inDesiredState"] for x in dsc_test(doc, host)))
        reg = next(n for n in host if n.startswith("reg-"))
        host[reg]["valueData"] = {"DWord": 0}  # planted drift
        bad = [x for x in dsc_test(doc, host) if not x["inDesiredState"]]
        self.assertEqual([x["name"] for x in bad], [reg])

    def test_negative_missing_registry_is_drift(self):
        doc = render(load())
        self.assertTrue(any(not x["inDesiredState"] for x in dsc_test(doc, {})))


if __name__ == "__main__":
    unittest.main()
