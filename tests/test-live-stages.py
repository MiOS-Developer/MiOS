#!/usr/bin/env python3
# AI-hint: Run install stages from a relocated fixture root as a live install does (MIOS_LIVE_APPLY=1): a stage must not remove or downgrade what a working machine already has. Run automation/mios-apply against fixture stages: order, selection, going on after a failure, the receipt, resuming.
# AI-related: automation/mios-apply, automation/05-repos.sh, automation/10-locale-theme.sh, automation/27-vm-gating.sh, automation/38-selinux.sh, automation/73-model-prep.sh, installation/mios-install.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Live-host behaviour of the install stages.

Every fixed path in a stage is moved under a temporary root and every host command is a shell
function, so nothing outside the fixture changes and no fixture file has to be executable.
"""
import json
import os
import pathlib
import re
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


class StageFixture(unittest.TestCase):
    """One relocated stage: self.root stands for /, self.calls for the host commands it ran."""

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
        source = re.sub(r'(?<=["\s])/(?=(usr|etc|var/lib|tmp)/)', f"{self.root}/", source)
        script = self.put(f"automation/{stage}.sh", source)
        for library in ("common.sh", "packages.sh"):
            self.put(f"automation/lib/{library}", stubs)
        logs = "".join(f'mios_{n}() {{ printf "{n.upper()} %s\\n" "$*"; }}\n'
                       for n in ("log", "ok", "step", "skip", "warn", "err"))
        self.calls = self.put("calls")
        harness = logs + stubs + f'. "{script}"\n'
        return subprocess.run(
            ["bash", "-c", harness, str(script)], capture_output=True, text=True, cwd=self.root, timeout=60,
            stdin=subprocess.DEVNULL,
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
        self.put("usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-45-x86_64")
        result = self.run_stage("05-repos", self.stubs, live=live, MIOS_VERSIONS_FEDORA="45",
                                MIOS_MIOSD_BIN="/usr/bin/true")
        self.assertEqual(result.returncode, 0, result.stderr)
        return self.calls.read_text()

    def test_live_host_keeps_its_installed_packages(self):
        """On B550 the distro-sync would have downgraded the patched compositor to the stock build."""
        calls = self.repos(live=True)
        self.assertNotRegex(calls, r"upgrade|distro-sync")
        self.assertIn("install build-toolchain", calls)
        calls = self.repos(live=False)
        self.assertIn("distro-sync", calls)


class VmGatingTests(StageFixture):
    def test_hv_sock_is_listed_once_by_its_module_name(self):
        modules = self.put("usr/lib/modules-load.d/mios.conf", "ntsync\n")
        for _ in range(2):
            result = self.run_stage("27-vm-gating", "systemctl() { :; }\n")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(modules.read_text(), "ntsync\nhv_sock\n")


class SelinuxTests(StageFixture):
    def test_live_host_loads_the_modules_it_stages(self):
        """Staged only, they waited for a reboot and then for a first-boot marker that was already set."""
        self.put("usr/libexec/mios/selinux-init", 'ls "$MODULES" | sed "s/^/load /" >> "$CALLS"\n')
        self.path("tmp").mkdir()
        for live in (True, False):
            result = self.run_stage("38-selinux", """
restorecon() { :; }
semanage() { cat >/dev/null; }
selinuxenabled() { :; }
mios_selinux_rdp_port() { :; }
checkmodule() { touch "${@: -2:1}"; }
semodule_package() { touch "$2"; }
""", live=live, MODULES=str(self.path("usr/share/selinux/packages/mios")))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual("load mios_coderun_broker.pp" in self.calls.read_text(), live)


class FanControlTests(StageFixture):
    def test_a_host_that_refuses_builds_keeps_its_fan_daemon(self):
        """An enforcing fapolicyd refuses the build scripts cargo compiles: the stage failed on every run."""
        for installed in (True, False):
            source = (ROOT / "automation/64-bake-fan-control.sh").read_text()
            check = source[source.index('if [[ "${MIOS_LIVE_APPLY'):source.index("URL=")]
            for permissive in (False, True):
                self.put("etc/fapolicyd/fapolicyd.conf", f"permissive = {int(permissive)}\n")
                check_here = re.sub(r"(?<= )/(?=(usr|etc)/)", f"{self.root}/", check)
                daemon = "/usr/bin/true" if installed else "/nonexistent"
                result = subprocess.run(
                    ["bash", "-c", "mios_warn() { :; }\nsystemctl() { :; }\n"
                     + check_here.replace(f"{self.root}/usr/bin/ventulusd", daemon) + "echo build"],
                    capture_output=True, text=True, env={"PATH": os.environ["PATH"], "MIOS_LIVE_APPLY": "1"})
                self.assertEqual(result.stdout == "", installed and not permissive, (installed, permissive, result))


class HyprlandTests(StageFixture):
    def test_live_host_keeps_its_compositor_with_its_plugins(self):
        """A bake-cache hit would install a compositor whose plugins only the build container can compile."""
        source = (ROOT / "automation/65-bake-hyprland.sh").read_text()
        produce = source[source.index("_hl_rpms="):source.index('install_packages_strict "console-pointer"')]
        for live, calls in ((True, ""), (False, "install hyprland.rpm\n")):
            result = subprocess.run(["bash", "-euo", "pipefail", "-c", """
mios_warn() { :; }
rpm() { echo hyprland; }
dnf() { [[ "$2" != install ]] || echo "install hyprland.rpm" >> "$CALLS"; }
_rpm_artifacts() { :; }
mios-bake-plan() {
    [[ "$2" != key ]] || echo cached
    [[ "$2" != restore ]] || { mkdir "$5/source"; touch "$5/hyprland-0.rpm" "$5/source/hyprland.src.rpm"; }
}
SCRIPT_DIR=.
""" + produce.replace("/usr/libexec/mios/", "") + '\necho "rc=$_hl_rc"'], capture_output=True, text=True, timeout=60,
                env={"PATH": os.environ["PATH"], "CALLS": str(self.put("calls")), "MIOS_LIVE_APPLY": str(int(live))})
            self.assertEqual((result.returncode, result.stdout), (0, f"rc={int(live)}\n"), result.stderr)
            self.assertEqual(self.path("calls").read_text(), calls)


    def test_live_host_holds_its_patched_release(self):
        """The strict install names only the version, so a newer stock release would replace the patched build."""
        source = (ROOT / "automation/65-bake-hyprland.sh").read_text()
        select = source[source.index('_hl_package="$('):source.index("_hl_rpms=")]
        for live, package in (("1", "hyprland-1.0-1.mios3"), ("0", "hyprland-1.0")):
            result = subprocess.run(["bash", "-euo", "pipefail", "-c", """
rpm() { [[ "$2" == --quiet ]] || echo hyprland-1.0-1.mios3; }
generator() { echo hyprland-1.0; }
install_packages_strict() { echo "$3"; }
""" + select.replace("/usr/libexec/mios/mios-gen", "generator")], capture_output=True, text=True, timeout=60,
                env={"PATH": os.environ["PATH"], "MIOS_LIVE_APPLY": live})
            self.assertEqual((result.returncode, result.stdout), (0, package + "\n"), result.stderr)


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


class ModelPrepTests(StageFixture):
    seed, store = "usr/share/mios/llamacpp/models", "var/lib/mios/llamacpp/models"
    spec = "head.gguf=org/repo:head,embed.gguf=org/repo:embed"
    stubs = """
restorecon() { echo "label ${1##*/}" >> "$CALLS"; }
curl() { while (($#)); do [[ "$1" != -o ]] || out="$2"; shift; done; [[ -n "${NET:-}" ]] && echo weights > "$out"; }
"""

    def models(self, spec, names, linked=True, **env):
        home = self.path(self.store if linked else self.seed)
        home.mkdir(parents=True)
        for name in (*names, ".ready"):
            (home / name).write_text("weights\n")
        if linked:
            self.path(self.seed).parent.mkdir(parents=True)
            self.path(self.seed).symlink_to(home)
        home.chmod(0o750)
        return home, self.run_stage("73-model-prep", self.stubs, MIOS_LLAMACPP_BAKE_MODELS=spec,
                                    MIOS_LLAMACPP_MODELS_DIR=str(self.path(self.seed)), **env)

    def assert_store_kept(self, home):
        self.assertTrue(self.path(self.seed).is_symlink(), "the link to the model store was replaced")
        self.assertEqual(self.path(self.seed).resolve(), home.resolve())
        self.assertTrue((home / ".ready").is_file(), "the inference lane lost its .ready gate")
        self.assertEqual(home.stat().st_mode & 0o777, 0o750)

    def test_linked_store_is_kept(self):
        home, result = self.models(self.spec, ("head.gguf", "embed.gguf"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assert_store_kept(home)

    def test_missing_model_is_added_to_the_linked_store(self):
        home, result = self.models(self.spec, ("head.gguf",), NET="1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assert_store_kept(home)
        self.assertEqual((home / "embed.gguf").read_text(), "weights\n")

    def test_a_vendored_model_belongs_to_the_store_like_a_downloaded_one(self):
        """Copied with root's own mode and label, it was unreadable for the confined inference lane."""
        self.put("usr/share/mios/vendored/models/embed.gguf", "vendored\n").chmod(0o600)
        home, result = self.models(self.spec, ("head.gguf",))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        model = home / "embed.gguf"
        self.assertEqual((model.read_text(), model.stat().st_mode & 0o777), ("vendored\n", 0o640))
        self.assertIn("label embed.gguf", self.calls.read_text())

    def test_failed_download_reports_failure_and_keeps_the_lane(self):
        home, result = self.models(self.spec, ("head.gguf",))
        self.assertNotEqual(result.returncode, 0)
        self.assert_store_kept(home)

    def test_unselected_models_are_not_deleted(self):
        snapshot = self.put("usr/share/mios/vllm/model/weights.safetensors", "weights\n")
        home, result = self.models("", ("head.gguf",), linked=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue((home / "head.gguf").is_file())
        result = self.run_stage("73-model-prep", self.stubs, MIOS_LLAMACPP_BAKE_MODELS="head.gguf=org/repo:head",
                                MIOS_LLAMACPP_MODELS_DIR=str(home))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue(snapshot.is_file(), "the heavy model snapshot was deleted")


if __name__ == "__main__":
    unittest.main()
