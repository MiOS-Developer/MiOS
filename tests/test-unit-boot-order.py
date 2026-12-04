#!/usr/bin/env python3
# AI-hint: Boot-graph tests for the MiOS units: with the preset roster enabled, no role target's start transaction has an ordering cycle (systemd breaks one by dropping a job, such as local-fs.target or paths.target), and every unit the roster enables is pulled in by something that a boot starts. The start-up health checks run on every host, and only a host with a previous image reboots on a failure.
# AI-related: usr/lib/systemd/system, usr/lib/systemd/system-preset/90-mios.preset, usr/share/mios/mios.toml [units], tests/test-install-fhs.py
import glob
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from unittest import mock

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
                key = key.strip()
                if not value.strip():
                    out[key] = []
                else:
                    out.setdefault(key, []).extend(value.split())
    return out


class UnitDirectives(unittest.TestCase):
    def test_empty_values_reset_dependencies(self):
        with tempfile.TemporaryDirectory(prefix="mios-unit-directives-") as tmp:
            path = pathlib.Path(tmp) / "fixture.service"
            path.write_text("[Unit]\nWants=old.service\nWants=\nWants=new.service\n"
                            "[Install]\nWantedBy=old.target\nWantedBy=\n")
            self.assertEqual(directives(path), {"Wants": ["new.service"], "WantedBy": []})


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
        own = subprocess.run(["rpm", "-ql", "systemd", "systemd-udev", "systemd-resolved"],
                             capture_output=True, text=True, check=True).stdout.splitlines()
        for path in own:
            if path.startswith(f"{HOST_UNITS}/") and os.path.exists(path):
                dest = cls.vendor / path[len(str(HOST_UNITS)) + 1:]
                dest.parent.mkdir(parents=True, exist_ok=True)
                if os.path.isdir(path) and not os.path.islink(path):
                    dest.mkdir(exist_ok=True)
                elif not dest.exists():
                    subprocess.run(["cp", "-a", path, str(dest)], check=True)
        subprocess.run(["cp", "-a", "--remove-destination", f"{ROOT}/usr/lib/systemd/system/.", str(cls.vendor)], check=True)
        # The HA role cannot start without these services of other packages.
        for name in ("corosync.service", "pacemaker.service"):
            (cls.vendor / name).write_text("[Service]\nExecStart=/usr/bin/true\n")
        cls.enabled = roster(ROOT / "usr/lib/systemd/system")
        done = subprocess.run(["systemctl", f"--root={cls.root}", "enable", "--", *cls.enabled],
                              capture_output=True, text=True)
        assert done.returncode == 0, done.stderr

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def cycles(self, target):
        """The ordering cycles of a boot into target. Fails when the command fails, or when a target that the
        boot starts does not load: systemd leaves it out, and with it every cycle through it."""
        # A wanted target that does not load is a debug message, and the command still succeeds.
        env = dict(os.environ, SYSTEMD_UNIT_PATH=f"{self.admin}:{self.vendor}", SYSTEMD_LOG_LEVEL="debug")
        done = subprocess.run(["systemd-analyze", "verify", "--man=no", "--generators=no", target],
                              capture_output=True, text=True, env=env, timeout=120)
        lines = sorted({line.strip() for line in (done.stdout + done.stderr).splitlines()})
        self.assertEqual(done.returncode, 0, [line for line in lines if f"{target}/start: " in line or line.startswith(f"Unit {target}")])
        self.assertEqual([line for line in lines if re.search(r"ignoring: Unit \S+\.target ", line)], [])
        return [line for line in lines if "ordering cycle" in line.lower()]

    def test_the_check_fails_when_its_command_fails(self):
        failed = subprocess.CompletedProcess([], 1, "", "")
        with mock.patch("subprocess.run", return_value=failed), self.assertRaises(self.failureException):
            self.cycles("multi-user.target")

    def test_the_check_fails_when_a_target_is_missing(self):
        # The role itself, and a target that its boot only wants.
        for missing in ("mios-compute.target", "local-fs.target"):
            with self.subTest(missing=missing):
                (self.vendor / missing).rename(self.root / missing)
                try:
                    with self.assertRaises(self.failureException):
                        self.cycles("mios-compute.target")
                finally:
                    (self.root / missing).rename(self.vendor / missing)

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

    def test_the_secrets_wait_for_a_writable_root_without_local_fs(self):
        # systemd drops local-fs.target when another package's unit makes a cycle with it.
        d = directives(ROOT / "usr/lib/systemd/system/mios-secret-init.service")
        self.assertIn("systemd-remount-fs.service", d["After"])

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
    """greenboot reboots on a failed required check so the boot loader can fall back to the previous image.
    The checks run on every host; a host without a previous image never reboots."""
    UNIT = "greenboot-healthcheck.service"
    CHECKS = sorted(str(path.relative_to(ROOT)) for folder in ("usr/lib", "etc")
                    for path in (ROOT / folder / "greenboot/check").glob("*/*"))

    def setUp(self):
        self.settings = [line for path in sorted((ROOT / f"usr/lib/systemd/system/{self.UNIT}.d").glob("*.conf"))
                         for line in path.read_text().splitlines()]

    def boot(self, images, check_status):
        """Run the unit's command on a host with that many images, where every check ends with check_status:
        (exit status, report, the checks that ran, the other commands that were called)."""
        command = ["/usr/libexec/greenboot/greenboot health-check"]  # the package's unit
        command += [line.partition("=")[2] for line in self.settings if re.match("ExecStart=.", line)]
        program = command[-1].split()[0].lstrip("/")
        with tempfile.TemporaryDirectory(prefix="mios-boot-checks-") as tmp:
            root = pathlib.Path(tmp)

            def put(name, text="", mode=0o644):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text)
                (root / name).chmod(mode)

            for name in ("ran", "called", "etc/motd.d/boot-status"):
                put(name)
            for check in self.CHECKS:
                put(check, f"#!/bin/bash\necho {check} >>{root}/ran\nexit {check_status}\n", (ROOT / check).stat().st_mode)
            for name in ("bin/grub2-editenv", "bin/systemctl", "bin/bootc", "bin/rpm-ostree", "usr/libexec/greenboot/greenboot"):
                put(name, f'#!/bin/bash\necho "${{0##*/}} $*" >>{root}/called\n', 0o755)
            # A package install has an entry for each kernel.
            for entry in ["kernel-1", "kernel-2", *[f"ostree-{n + 1}" for n in range(images)]]:
                put(f"boot/loader/entries/{entry}.conf")
            if images:
                put("run/ostree-booted")
            if (ROOT / program).is_file():
                # The absolute paths it uses are those of the fixture.
                put(program, re.sub(r"(?<=[\s(])/(?=boot/|etc/|run/|usr/lib)", f"{root}/", (ROOT / program).read_text()))
            (root / "bin/bash").symlink_to(shutil.which("bash"))
            done = subprocess.run(["bash", str(root / program)], capture_output=True, text=True, timeout=60,
                                  env={"PATH": f"{root}/bin"})
            return (done.returncode, done.stdout + (root / "etc/motd.d/boot-status").read_text(),
                    sorted((root / "ran").read_text().split()), (root / "called").read_text().splitlines())

    def test_every_check_runs_and_reports_without_a_previous_image(self):
        self.assertEqual([line for line in self.settings if re.match("(Exec)?(Condition|Assert)", line)], [],
                         "a condition skips every check")
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            self.assertNotIn(self.UNIT, tomllib.load(f)["security"]["preset_hold"]["units"], "an installed host leaves it off")
        for images in (0, 1):
            for check_status, word, verdict in ((1, "FAILED", "RED"), (0, "passed", "GREEN")):
                with self.subTest(images=images, check_status=check_status):
                    status, output, ran, _ = self.boot(images, check_status)
                    self.assertEqual(ran, self.CHECKS)
                    self.assertEqual(len(re.findall(f"^{word}: ", output, re.M)), len(self.CHECKS), output)
                    self.assertIn(f"status is {verdict}", output)
                    self.assertEqual(status, check_status)

    def test_nothing_reboots_or_rolls_back_without_a_previous_image(self):
        for images in (0, 1):
            with self.subTest(images=images):
                # GRUB boots another entry once a counter that is left behind runs out.
                self.assertEqual(self.boot(images, 1)[3], ["grub2-editenv - unset boot_counter"])
        self.assertEqual(self.boot(2, 1)[3], ["greenboot health-check"], "greenboot decides when there is a previous image")


if __name__ == "__main__":
    unittest.main(verbosity=2)
