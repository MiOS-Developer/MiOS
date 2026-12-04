#!/usr/bin/env python3
# AI-hint: Boot-graph tests for the MiOS units: with the preset roster enabled, no role target's start transaction has an ordering cycle (systemd breaks one by dropping a job, such as local-fs.target or paths.target), and every unit the roster enables is pulled in by something that a boot starts. greenboot's health check, which reboots on a failure, runs only on an image boot.
# AI-related: usr/lib/systemd/system, usr/lib/systemd/system-preset/90-mios.preset, usr/share/mios/mios.toml [units], tests/test-install-fhs.py
import glob
import os
import pathlib
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
HOST_UNITS = pathlib.Path("/usr/lib/systemd/system")
ROLES = ("compute", "controller", "endpoint", "ha-node", "headless", "hybrid", "k3s-master")
PULLS = ("Wants", "Requires", "BindsTo", "Upholds")
# Enabled units that no role target pulls in, and what starts them instead.
STARTED_ELSEWHERE = {
    "mios-verify.service": "the initrd: initrd-root-fs.target",
}


def roster(unit_dir):
    """The roster's `enable` units that exist in unit_dir, templates without an instance left out."""
    units = {}
    for preset in sorted(glob.glob(str(ROOT / "usr/lib/systemd/system-preset/*mios*.preset"))):
        for line in pathlib.Path(preset).read_text().splitlines():
            words = line.split()
            if len(words) >= 2 and words[0] in ("enable", "disable"):
                units.setdefault(words[1], words[0])
    return [u for u, what in units.items() if what == "enable" and (unit_dir / u).exists() and "@." not in u]


def directives(path):
    """{key: [words]} of one unit file; repeated keys add up, an empty value resets."""
    out, section = {}, ""
    text = path.read_text(errors="replace").replace("\\\n", " ")
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("["):
            section = line
        elif "=" in line and not line.startswith(("#", ";")):
            key, value = line.split("=", 1)
            if section in ("[Unit]", "[Install]"):
                out.setdefault(key.strip(), []).extend(value.split())
    return out


class BootGraph(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(prefix="mios-boot-order-")
        cls.root = pathlib.Path(cls.tmp.name)
        cls.vendor = cls.root / "usr/lib/systemd/system"
        cls.admin = cls.root / "etc/systemd/system"
        cls.vendor.mkdir(parents=True)
        cls.admin.mkdir(parents=True)
        # systemd's own units first, then the tree's, which win.
        own = subprocess.run(["rpm", "-ql", "systemd", "systemd-udev", "systemd-resolved", "systemd-networkd"],
                             capture_output=True, text=True).stdout.splitlines()
        for path in own:
            if path.startswith(f"{HOST_UNITS}/") and os.path.exists(path):
                dest = cls.vendor / path[len(str(HOST_UNITS)) + 1:]
                dest.parent.mkdir(parents=True, exist_ok=True)
                if os.path.isdir(path) and not os.path.islink(path):
                    dest.mkdir(exist_ok=True)
                elif not dest.exists():
                    subprocess.run(["cp", "-a", path, str(dest)], check=True)
        subprocess.run(["cp", "-a", "--remove-destination", f"{ROOT}/usr/lib/systemd/system/.", str(cls.vendor)], check=True)
        cls.enabled = roster(ROOT / "usr/lib/systemd/system")
        done = subprocess.run(["systemctl", f"--root={cls.root}", "enable", "--", *cls.enabled],
                              capture_output=True, text=True)
        assert done.returncode == 0, done.stderr

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def cycles(self, target):
        env = dict(os.environ, SYSTEMD_UNIT_PATH=f"{self.admin}:{self.vendor}", SYSTEMD_LOG_LEVEL="info")
        out = subprocess.run(["systemd-analyze", "verify", "--man=no", "--generators=no", target],
                             capture_output=True, text=True, env=env, timeout=120)
        return sorted({line.strip() for line in (out.stdout + out.stderr).splitlines()
                       if "ordering cycle" in line.lower()})

    def test_the_check_sees_a_cycle(self):
        unit = self.vendor / "test-cycle.service"
        link = self.admin / "multi-user.target.wants/test-cycle.service"
        unit.write_text("[Unit]\nBefore=basic.target\n[Service]\nType=oneshot\nExecStart=/usr/bin/true\n")
        link.symlink_to(unit)
        try:
            self.assertTrue([c for c in self.cycles("multi-user.target") if "test-cycle.service" in c])
        finally:
            link.unlink()
            unit.unlink()

    def test_no_role_target_has_an_ordering_cycle(self):
        for role in ROLES:
            with self.subTest(role=role):
                self.assertTrue((self.vendor / f"mios-{role}.target").exists(), role)
                self.assertEqual(self.cycles(f"mios-{role}.target"), [])

    def test_no_unit_is_ordered_both_before_and_after_the_same_unit(self):
        wrong = {}
        for path in sorted((ROOT / "usr/lib/systemd/system").glob("*.*")):
            if path.is_file():
                d = directives(path)
                both = set(d.get("Before", ())) & set(d.get("After", ()))
                if both:
                    wrong[path.name] = sorted(both)
        self.assertEqual(wrong, {})

    def pulled_in(self):
        """Every unit a boot into any role target starts, by Wants-type dependencies and .wants links."""
        seen, queue = set(), ["default.target", "graphical.target"] + [f"mios-{r}.target" for r in ROLES]
        while queue:
            unit = queue.pop()
            if unit in seen:
                continue
            seen.add(unit)
            for base in (self.admin, self.vendor):
                for suffix in ("wants", "requires", "upholds"):
                    queue += os.listdir(base / f"{unit}.{suffix}") if (base / f"{unit}.{suffix}").is_dir() else []
                files = [base / unit] + sorted((base / f"{unit}.d").glob("*.conf"))
                for path in files:
                    if path.is_file():
                        d = directives(path)
                        queue += [w for key in PULLS for w in d.get(key, ())]
        return seen

    def test_every_enabled_unit_is_started_by_a_boot(self):
        pulled = self.pulled_in()
        triggered = set()
        for u in pulled:
            stem, _, kind = u.rpartition(".")
            if kind in ("timer", "path", "socket"):
                triggered.add(f"{stem}.service")
        orphans = [u for u in self.enabled if u not in pulled and u not in triggered and u not in STARTED_ELSEWHERE]
        self.assertEqual(orphans, [], "enabled, but nothing that a boot starts pulls them in")


class PodMembers(unittest.TestCase):
    def test_a_pod_does_not_start_the_container_that_replaces_a_native_service(self):
        """Quadlet makes a pod start its containers: the node container then stopped mios-node.service."""
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            containers = tomllib.load(f)["containers"]
        pulled = [name for name, c in containers.items() if isinstance(c, dict)
                  and c.get("Unit", {}).get("Conflicts") and c.get("Container", {}).get("Pod")
                  and c["Container"].get("StartWithPod") != "false"]
        self.assertEqual(pulled, [])


class BootHealthCheck(unittest.TestCase):
    """greenboot reboots on a failed required check so the boot loader can fall back to the previous
    image: only an image boot has one."""

    def test_a_package_mode_host_is_never_rebooted_by_a_failed_check(self):
        conditions = []
        for path in sorted((ROOT / "usr/lib/systemd/system/greenboot-healthcheck.service.d").glob("*.conf")):
            conditions += [line for line in path.read_text().splitlines() if line.startswith("Condition")]
        self.assertTrue(conditions, "greenboot-healthcheck.service runs, and reboots, on every host")
        cmdline = pathlib.Path("/proc/cmdline").read_text().split()
        image = os.path.exists("/run/ostree-booted") or any(w.split("=")[0] == "composefs" for w in cmdline)
        done = subprocess.run(["systemd-analyze", "condition", *conditions], capture_output=True, text=True)
        self.assertEqual(done.returncode == 0, image, done.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
