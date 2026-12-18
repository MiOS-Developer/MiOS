#!/usr/bin/env python3
"""Task 2473: `field-image.sh verify DIR` fails, naming the path, when the media layout is incomplete."""
import json, os, shutil, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "installation", "field-image.sh")
CFG = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
MEMTEST = "Live_Operating_Systems/Memtest86+.efi"


def entries():
    return {k: v["path"] for k, v in CFG["field"]["image"]["files"].items()}


@unittest.skipUnless(shutil.which("jq"), "jq missing")
class VerifyLayout(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.d = t.name
        req = CFG["field"]["image"]["verify"]["required_paths"].split()
        for p in req + list(entries().values()) + [MEMTEST]:
            self.put(p, "x")
        aliases = [{"image": "/" + p, "alias": k} for k, p in entries().items()]
        self.put("ventoy/ventoy.json", json.dumps({"menu_alias": aliases}))

    def put(self, rel, text):
        f = os.path.join(self.d, rel); os.makedirs(os.path.dirname(f), exist_ok=True)
        open(f, "w").write(text)

    def verify(self):
        env = dict(os.environ, HOME=self.d, MIOS_NO_COLOR="1")
        return subprocess.run(["bash", SCRIPT, "verify", self.d], capture_output=True, text=True, env=env)

    def test_complete_layout_passes(self):
        r = self.verify(); self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_each_missing_required_path_fails_naming_it(self):
        for p in CFG["field"]["image"]["verify"]["required_paths"].split() + [MEMTEST] + list(entries().values()):
            with self.subTest(p=p):
                f = os.path.join(self.d, p); data = open(f).read(); os.remove(f)
                r = self.verify()
                self.assertNotEqual(r.returncode, 0); self.assertIn(p, r.stdout + r.stderr)
                open(f, "w").write(data)

    def test_empty_loader_config_fails(self):
        self.put("ventoy/ventoy.json", "")
        self.assertNotEqual(self.verify().returncode, 0)

    def test_loader_config_naming_absent_file_fails(self):
        j = json.load(open(os.path.join(self.d, "ventoy/ventoy.json")))
        j["menu_alias"].append({"image": "/nope.iso", "alias": "x"})
        self.put("ventoy/ventoy.json", json.dumps(j))
        r = self.verify(); self.assertNotEqual(r.returncode, 0); self.assertIn("nope.iso", r.stdout + r.stderr)

    def test_loader_config_without_a_start_entry_fails(self):
        self.put("ventoy/ventoy.json", json.dumps({"menu_alias": []}))
        self.assertNotEqual(self.verify().returncode, 0)


if __name__ == "__main__":
    unittest.main()
