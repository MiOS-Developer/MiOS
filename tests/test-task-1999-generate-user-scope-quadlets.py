#!/usr/bin/env python3
"""task_1999: user-scope quadlets keep a rootless, default.target posture."""
import glob, os, re, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
USERS = os.path.join(ROOT, "usr/share/containers/systemd/users")


def keys(text):
    """Active (non-comment) key=value pairs grouped by section."""
    out, sec = {}, None
    for ln in text.splitlines():
        ln = ln.strip()
        if not ln or ln.startswith("#"):
            continue
        m = re.match(r"\[(\w+)\]$", ln)
        if m:
            sec = m.group(1)
            continue
        if "=" in ln and sec:
            k, v = ln.split("=", 1)
            out.setdefault((sec, k), []).append(v)
    return out


def violations(text):
    k = keys(text)
    bad = []
    if k.get(("Install", "WantedBy")) != ["default.target"]:
        bad.append("WantedBy must be default.target")
    if ("Container", "Privileged") in k or ("Container", "AddCapability") in k:
        bad.append("privileged posture")
    if ("Container", "SecurityLabelDisable") in k:
        bad.append("selinux disabled")
    if k.get(("Unit", "ConditionUser")) != ["!@system"]:
        bad.append("missing ConditionUser=!@system")
    return bad


class UserScope(unittest.TestCase):
    def test_sandbox(self):
        p = os.path.join(USERS, "mios-coderun-sandbox@.container")
        self.assertEqual(violations(open(p).read()), [])

    def test_no_multi_user_target_in_user_tree(self):
        for p in glob.glob(USERS + "/*.container"):
            self.assertNotIn("multi-user.target", "".join(
                l for l in open(p) if not l.startswith("#")), p)

    def test_negative_cases(self):
        good = ("[Unit]\nConditionUser=!@system\n[Container]\n[Install]\nWantedBy=default.target\n")
        self.assertEqual(violations(good), [])
        self.assertTrue(violations(good.replace("default.target", "multi-user.target")))
        self.assertTrue(violations(good.replace("[Container]", "[Container]\nPrivileged=true")))
        self.assertTrue(violations(good.replace("ConditionUser=!@system\n", "")))


def render_preset(ssot):
    """Mirror of mios-unit-gen's user_preset::render_user_preset."""
    p = ssot["user_preset"]
    out = p["header"]
    for e in p.get("entry", []):
        if not e.get("join"):
            out += "\n"
        if e.get("comment"):
            out += e["comment"] + "\n"
        out += "".join("enable %s\n" % u for u in e.get("enable", []))
    return out


def preset_problems(ssot, units_dir):
    bad = []
    for e in ssot.get("user_preset", {}).get("entry", []):
        for u in e.get("enable", []):
            if not os.path.isfile(os.path.join(units_dir, u)) and u not in ssot.get("user_units", {}):
                bad.append("no unit file: " + u)
    for n, u in ssot.get("user_units", {}).items():
        w = u.get("Install", {}).get("WantedBy", "")
        if "multi-user.target" in (w if isinstance(w, str) else " ".join(w)):
            bad.append("system target: " + n)
    return bad


class UserPreset(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            cls.ssot = tomllib.load(f)
        cls.units = os.path.join(ROOT, "usr/lib/systemd/user")

    def test_preset_is_projected_from_ssot(self):
        self.assertIn("user_preset", self.ssot)
        with open(os.path.join(ROOT, "usr/lib/systemd/user-preset/90-mios.preset")) as f:
            self.assertEqual(f.read(), render_preset(self.ssot))

    def test_generator_registers_user_preset(self):
        for rel, needle in (("tools/native/mios-unit-gen/src/main.rs", '"user-preset"'),
                            ("tools/native/mios-unit-gen/src/user_preset.rs", "render_user_preset")):
            with open(os.path.join(ROOT, rel)) as f:
                self.assertIn(needle, f.read(), rel)

    def test_preset_units_ship_and_use_user_targets(self):
        self.assertEqual(preset_problems(self.ssot, self.units), [])

    def test_negative_cases(self):
        bad = {"user_preset": {"header": "", "entry": [{"enable": ["mios-nope.service"]}]},
               "user_units": {"x.service": {"Install": {"WantedBy": "multi-user.target"}}}}
        self.assertEqual(len(preset_problems(bad, self.units)), 2)
        drifted = dict(self.ssot["user_preset"], header="# other\n")
        self.assertNotEqual(render_preset({"user_preset": drifted}), render_preset(self.ssot))


if __name__ == "__main__":
    unittest.main()
