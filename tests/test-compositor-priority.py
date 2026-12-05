#!/usr/bin/env python3
# AI-hint: Compositors before everything else ([desktop.compositor]): every compositor MiOS starts is covered, the service
# has only the rights it needs, and what a pinned compositor starts is not pinned (the fork guard is built and run).
# AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/compositor.rs, usr/lib/systemd/system/mios-compositor.service,
# AI-related: usr/share/mios/hyprland/plugins/mios-pacing/fork_guard.hpp, automation/65-bake-hyprland.sh
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PACING = os.path.join(ROOT, "usr/share/mios/hyprland/plugins/mios-pacing")


def text(path):
    with open(os.path.join(ROOT, path), encoding="utf-8") as fh:
        return fh.read()


class CompositorPriority(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.d = tomllib.loads(text("usr/share/mios/mios.toml"))
        cls.c = cls.d["desktop"].get("compositor", {})

    def test_every_compositor_mios_starts_is_covered(self):
        pin = {p["path"]: p["pin"] for p in self.c["programs"]}
        self.assertEqual(pin["/usr/bin/Hyprland"], "guard")
        self.assertIn("/usr/bin/" + self.d["desktop"]["greeter"]["compositor"], pin)
        # It starts every application itself, and nothing would give those their cores back.
        self.assertEqual(pin["/usr/bin/gnome-shell"], "never")

    def test_priority_is_below_sound(self):
        self.assertTrue(self.c["enabled"])
        self.assertIn(self.c["priority"], range(1, 10))

    def test_the_number_of_cores_is_measured(self):
        for key in self.c:
            self.assertNotRegex(key, r"^(cpus|cores|cpu_list)$")
        self.assertGreaterEqual(self.c["min_threads"], 2, "on one hardware thread frames were lost")

    def test_the_service_runs_on_every_machine_with_few_rights(self):
        unit = text("usr/lib/systemd/system/mios-compositor.service")
        self.assertIn("ExecStart=/usr/bin/miosd compositor serve", unit)
        self.assertIn("CapabilityBoundingSet=CAP_SYS_NICE CAP_SYS_PTRACE\n", unit)
        self.assertIn("\nDynamicUser=yes\n", unit, "root with CAP_SYS_PTRACE can write to every program's memory")
        self.assertRegex(unit, r"SystemCallFilter=~@debug process_vm_readv process_vm_writev")
        self.assertNotIn("RestrictRealtime=yes", unit)
        self.assertIn("\nConditionVirtualization=|wsl\n", unit, "systemd counts WSL as a container")
        self.assertIn("\nenable mios-compositor.service\n", text("usr/lib/systemd/system-preset/90-mios.preset"))
        self.assertIn("mios-compositor", self.d["blade"]["seat_side"])

    def test_nothing_pins_the_session(self):
        # An affinity of the session or its starter would hold every program started from the desktop.
        for path in ("usr/libexec/mios/mios-greeter-session", "usr/share/mios/hyprland/session.lua"):
            self.assertNotRegex(text(path), r"\b(taskset|chrt)\b", path)
        for name, unit in {**self.d["units"], **self.d["user_units"]}.items():
            if re.match(r"(user|session|app)(-|@|\.)", name):
                for table in unit.values():
                    if isinstance(table, dict):
                        self.assertFalse({"CPUAffinity", "AllowedCPUs"} & set(table), name)

    def test_one_program_has_one_capability(self):
        exe = self.c["gpu_priority_exec"]
        self.assertIn(os.path.basename(exe), self.d["build"]["native"]["categories"]["services"]["binaries"])
        calls = []
        for name in sorted(os.listdir(os.path.join(ROOT, "automation"))):
            if name.endswith(".sh"):
                calls += [(name, l.strip()) for l in text("automation/" + name).splitlines()
                          if re.search(r"\bsetcap\s", l) and not l.lstrip().startswith("#")]
        self.assertEqual([n for n, _ in calls], ["65-bake-hyprland.sh"], calls)
        self.assertIn('setcap cap_sys_nice=p "$_prio"', calls[0][1])

    def test_the_plugin_frees_what_the_compositor_starts(self):
        src = text("usr/share/mios/hyprland/plugins/mios-pacing/main.cpp")
        init = src[src.index("PLUGIN_INIT(HANDLE handle)"):]
        self.assertIn("MiosForkGuard::arm()", init)
        self.assertIn("MiosNiceCap::giveUp()", init)
        self.assertIn("MiosForkGuard::disarm()", src[src.index("void PLUGIN_EXIT()"):])
        marker = re.search(r'MARKER = "([^"]+)"', text("usr/share/mios/hyprland/plugins/mios-pacing/fork_guard.hpp")).group(1)
        self.assertIn('"/memfd:%s"' % marker, text("src/mios-rs/miosd/src/compositor.rs"))

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_fork_guard_runs(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = os.path.join(tmp, "fork-guard")
            subprocess.run(["g++", "-O1", "-std=c++2b", "-Wall", os.path.join(PACING, "tests/fork_guard_test.cpp"), "-o", exe],
                           check=True)
            try:
                p = subprocess.run([exe], capture_output=True, text=True, timeout=60)
            except PermissionError:
                self.skipTest("programs may not run from " + tmp)
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)


if __name__ == "__main__":
    unittest.main()
