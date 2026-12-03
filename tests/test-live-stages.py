#!/usr/bin/env python3
# AI-hint: Run install stages from a relocated fixture root as a live install does (MIOS_LIVE_APPLY=1): a stage must not remove or downgrade what a working machine already has.
# AI-related: automation/05-repos.sh, automation/10-locale-theme.sh, automation/27-vm-gating.sh, installation/mios-install.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Live-host behaviour of the install stages.

Every fixed path in a stage is moved under a temporary root and every host command is a shell
function, so nothing outside the fixture changes and no fixture file has to be executable.
"""
import os
import pathlib
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


class StageFixture(unittest.TestCase):
    """One relocated stage: self.root stands for /, self.calls for the host commands it ran."""

    prefixes = ("/usr/", "/etc/", "/var/lib/")

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="mios-live-stage-")
        self.addCleanup(self._tmp.cleanup)
        self.root = pathlib.Path(self._tmp.name)

    def path(self, name):
        return self.root / name.lstrip("/")

    def put(self, name, text=""):
        path = self.path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def run_stage(self, stage, stubs, live=True, **env):
        source = (ROOT / "automation" / f"{stage}.sh").read_text()
        for prefix in self.prefixes:
            source = source.replace(f'"{prefix}', f'"{self.root}{prefix}')
            source = source.replace(f" {prefix}", f" {self.root}{prefix}")
        script = self.put(f"automation/{stage}.sh", source)
        for library in ("common.sh", "packages.sh"):
            self.put(f"automation/lib/{library}", stubs)
        logs = "".join(f'mios_{n}() {{ printf "{n.upper()} %s\\n" "$*"; }}\n'
                       for n in ("log", "ok", "step", "skip", "warn", "err"))
        self.calls = self.put("calls")
        harness = logs + stubs + f'. "{script}"\n'
        return subprocess.run(
            ["bash", "-c", harness, "bash"], capture_output=True, text=True, cwd=self.root, timeout=60,
            env={"PATH": os.environ["PATH"], "HOME": str(self.root), "CALLS": str(self.calls),
                 "MIOS_LIVE_APPLY": "1" if live else "0", **env})


class ReposTests(StageFixture):
    stubs = """
DNF_BIN=dnf; DNF_SETOPT=()
dnf() { printf 'dnf %s\\n' "$*" >> "$CALLS"; }
rpm() { printf '45\\n'; }
install_packages_strict() { printf 'install %s\\n' "$1" >> "$CALLS"; }
"""

    def repos(self, live):
        conf = self.path("usr/lib/dnf/dnf.conf")
        if not conf.exists():
            self.put("usr/lib/dnf/dnf.conf", "[main]\ninstall_weak_deps=False\nInstall_weak_deps=False\n")
        self.put("usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-45-x86_64")
        result = self.run_stage("05-repos", self.stubs, live=live, MIOS_VERSIONS_FEDORA="45",
                                MIOS_MIOSD_BIN="/usr/bin/true")
        self.assertEqual(result.returncode, 0, result.stderr)
        return self.calls.read_text(), conf.read_text()

    def test_live_host_keeps_its_installed_packages(self):
        """On B550 the distro-sync would have downgraded the patched compositor to the stock build."""
        calls, _ = self.repos(live=True)
        self.assertNotRegex(calls, r"upgrade|distro-sync")
        self.assertIn("install build-toolchain", calls)
        calls, _ = self.repos(live=False)
        self.assertIn("distro-sync", calls)

    def test_weak_dependency_setting_is_valid_and_not_repeated(self):
        for _ in range(2):
            _, conf = self.repos(live=True)
        self.assertEqual(conf, "[main]\ninstall_weak_deps=False\n")


class VmGatingTests(StageFixture):
    def test_hv_sock_is_listed_once_by_its_module_name(self):
        modules = self.put("usr/lib/modules-load.d/mios.conf", "ntsync\n")
        for _ in range(2):
            result = self.run_stage("27-vm-gating", "systemctl() { :; }\n")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(modules.read_text(), "ntsync\nhv_sock\n")


class LocaleThemeTests(StageFixture):
    def test_compiled_dconf_databases_stay_where_dconf_reads_them(self):
        """Moving them away took the theme, fonts and MiOS shortcuts out of every session."""
        self.put("etc/dconf/db/local.d/00-mios-theme", "[org/gnome/desktop/interface]\n")
        for live in (True, False):
            result = self.run_stage("10-locale-theme", f"""
flatpak() {{ :; }}
glib-compile-schemas() {{ :; }}
dconf() {{ echo compiled > "{self.root}/etc/dconf/db/local"; }}
""", live=live)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(self.path("etc/dconf/db/local").is_file(), "the compiled database was moved away")


if __name__ == "__main__":
    unittest.main()
