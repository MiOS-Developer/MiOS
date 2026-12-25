#!/usr/bin/env python3
# AI-hint: Run install stages from a relocated fixture root as a live install does (MIOS_LIVE_APPLY=1): a stage must not remove or downgrade what a working machine already has. Run automation/mios-apply against fixture stages: order, selection, going on after a failure, the receipt, resuming.
# AI-related: automation/mios-apply, automation/05-repos.sh, automation/10-locale-theme.sh, automation/27-vm-gating.sh, automation/38-selinux.sh, automation/73-model-prep.sh, installation/mios-install.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Live-host behaviour of the install stages.

Every fixed path in a stage is moved under a temporary root and every host command is a shell
function, so nothing outside the fixture changes and no fixture file has to be executable.
"""
import json
import importlib.machinery
import importlib.util
import os
import pathlib
import re
import subprocess
import shlex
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


class SandboxImageTests(StageFixture):
    def sandbox(self, argument, **env):
        """The sandbox_image function of mios-ai-firstboot, as stage 54 or the first boot calls it."""
        self.put("etc/mios/containers/coderun-sandbox/Dockerfile")
        self.put("usr/libexec/mios/mios-codemode-api.py", "shim\n")
        self.put("usr/libexec/mios/57-mios-sys-build.sh", 'echo "base $*" >> "$CALLS"; : > "$BASE"\n')
        source = (ROOT / "usr/libexec/mios/mios-ai-firstboot").read_text()
        function = source[source.index("sandbox_image() {"):source.index("if [ \"${1:-}\" = --sandbox-image ]")]
        function = function.replace("/usr/libexec/mios/mios-toml-get", "toml_get")
        return subprocess.run(["bash", "-c", """
log() { echo "$*"; }
id() { echo 850; }
toml_get() { echo 20; }
df() { printf 'Avail\\n%sG\\n' "$FREE"; }
podman() { :; }
sudo() {
    case "$*" in
        *"image exists localhost/mios-base"*) [[ -e "$BASE" ]] ;;
        *"image exists"*) return 1 ;;
        *" build "*) [[ -e "$BASE" ]] || { echo "no mios-base"; return 125; } ;;
    esac
}
""" + re.sub(r"(?<=[ =])/(?=(etc|usr)/)", f"{self.root}/", function) + f"sandbox_image {argument}"],
            capture_output=True, text=True, timeout=60,
            env={"PATH": os.environ["PATH"], "CALLS": str(self.put("calls")), "BASE": str(self.path("base")), **env})

    def test_first_boot_has_the_tool_shim_and_says_why_a_build_fails(self):
        """Two machines had no code sandbox: the build context lacked the shim and the log hid the error."""
        result = self.sandbox("", FREE="90")
        self.assertIn("no mios-base", result.stdout, result.stderr)
        self.assertEqual(self.path("etc/mios/containers/coderun-sandbox/mios_tools.py").read_text(), "shim\n")
        self.assertEqual(self.path("calls").read_text(), "", "a first boot must not build 13 GB unasked")

    def test_the_stage_builds_the_missing_base_image_where_it_fits(self):
        """Nothing gave the sandbox account its base image, so a live install never had the sandbox."""
        full = self.sandbox("build-base", FREE="8")
        self.assertEqual((full.returncode, self.path("calls").read_text()), (1, ""), full.stdout)
        self.assertIn("needs 20 GB", full.stdout)
        result = self.sandbox("build-base", FREE="90")
        self.assertEqual((result.returncode, self.path("calls").read_text()), (0, "base --base-only\n"), result.stdout)

    def test_stage_54_builds_the_image_of_a_running_machine(self):
        self.put("usr/libexec/mios/mios-ai-firstboot", 'echo "firstboot $*" >> "$CALLS"\n')
        result = self.run_stage("54-bake-coderun-sandbox", "log() { :; }\npodman() { :; }\n")
        self.assertEqual((result.returncode, self.calls.read_text()), (0, "firstboot --sandbox-image\n"), result.stderr)


    def test_stage_54_delegates_to_the_service_builder_without_modifying_context(self):
        source = self.put("ctx/etc/mios/containers/coderun-sandbox/Dockerfile", "FROM scratch\n")
        shim = self.put("ctx/usr/libexec/mios/mios-codemode-api.py", "shim\n")
        self.put("usr/libexec/mios/57-mios-sys-build.sh",
                 """printf '%s\n' "$@" >> "$CALLS"
test -f "$2/Dockerfile" && test -f "$3"
""")
        result = self.run_stage("54-bake-coderun-sandbox",
                                "log() { :; }\npodman() { return 99; }\n",
                                live=False, CTX=str(self.path("ctx")))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls.read_text().splitlines(),
                         ["--coderun-sandbox", str(source.parent), str(shim)])
        self.assertFalse(source.with_name("mios_tools.py").exists())

    def test_sandbox_uses_the_base_store_and_cache_backed_scratch(self):
        script = (ROOT / "usr/libexec/mios/57-mios-sys-build.sh").read_text()
        script = re.sub(r'(?<=[\s"=])/usr/', f"{self.root}/usr/", script)
        script = self.put("builder.sh", script)
        paths = self.put("usr/lib/mios/paths.sh")
        self.assertTrue(paths.is_file())
        resolver = self.put("usr/bin/mios-resolver", """#!/bin/bash
printf 'MIOS_MCP_PACKAGES=bash\nMIOS_AGENT_CLI_BUILD_PACKAGES=git\n'
""")
        getter = self.put("usr/bin/mios-toml-get", """#!/bin/bash
case "$2" in
image|login_db) echo localhost/sample:latest ;;
source_url) echo https://example.test/sample ;;
build_jobs) echo 2 ;;
build_memory) echo 2g ;;
go_memory_limit) echo 1GiB ;;
*) echo sample ;;
esac
""")
        podman = self.put("usr/bin/podman", """#!/bin/bash
printf '%s\n' "$CONTAINERS_STORAGE_CONF $TMPDIR $*" >> "$CALLS"
case "$*" in
  *'build '*'mios-coderun-sandbox:latest '*)
      ctx="${@: -1}"
      [[ "$ctx" == "$SCRATCH/tmp/coderun-context."* ]] || exit 20
      [[ "$(cat "$ctx/mios_tools.py")" == shim ]] || exit 21
      [[ -f "$ctx/Dockerfile" && -f "$ctx/exec-init.c" ]] || exit 22
      [[ "$(stat -c '%a' "$ctx")" == 700 ]] || exit 23
      [[ "$(stat -c '%a' "$ctx/exec-init.c")" == 644 ]] || exit 24 ;;
esac
""")
        self.path("usr/bin/env").symlink_to("/usr/bin/env")
        for tool in (resolver, getter, podman):
            tool.chmod(0o755)
        source = self.put("ctx/Dockerfile", "FROM scratch\n")
        exec_init = self.put("ctx/exec-init.c", "int main(void) { return 0; }\n")
        shim = self.put("shim.py", "shim\n")
        scratch = self.path("cache")
        store = self.path("store")
        calls = self.put("calls")
        def run():
            return subprocess.run(
                ["bash", str(script), "--coderun-sandbox", str(source.parent), str(shim)],
                check=False, capture_output=True, text=True, timeout=15,
                env={"PATH": os.environ["PATH"], "SCRATCH": str(scratch),
                     "STORE": str(store), "CALLS": str(calls)})
        result = run()
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        base_build, base_verify, sandbox_build, sandbox_verify = calls.read_text().splitlines()
        for call in (base_build, base_verify, sandbox_build, sandbox_verify):
            self.assertIn(f"{scratch}/storage.conf", call)
            self.assertIn(f"--root {store} --runroot {scratch}/run", call)
        for call in (base_build, sandbox_build):
            self.assertIn(f"{scratch}/tmp", call)
        self.assertIn("image exists localhost/mios-coderun-sandbox:latest", sandbox_verify)
        self.assertFalse(source.with_name("mios_tools.py").exists())
        self.assertEqual(list((scratch / "tmp").glob("coderun-context.*")), [])

        calls.write_text("")
        exec_init.unlink()
        exec_init.symlink_to(shim)
        rejected = run()
        self.assertEqual(rejected.returncode, 2, rejected.stderr + rejected.stdout)
        self.assertIn("not symlinks", rejected.stdout)
        self.assertEqual(calls.read_text(), "", "reject linked build inputs before invoking Podman")


class K3sPolicyTests(StageFixture):
    def test_a_running_machine_stages_the_policy_from_a_private_directory(self):
        """In /tmp/k3s-selinux, another user of the machine could have put the policy that root then installs."""
        planted = self.put("tmp/k3s-selinux/k3s.te", "planted\n")
        result = self.run_stage("37-k3s-selinux", """
install_packages() { :; }
record_version() { :; }
git() { [[ "$1" != clone ]] || { mkdir -p "${@: -1}/policy/coreos"; echo upstream > "${@: -1}/policy/coreos/k3s.te"; }; }
make() { cp k3s.te k3s.pp; }
""")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.path("usr/share/selinux/packages/mios/k3s.pp").read_text(), "upstream\n")
        self.assertEqual(planted.read_text(), "planted\n")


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
""", live=live, MIOS_MIOSD_BIN="/usr/bin/true")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(self.path("etc/dconf/db/local").is_file(), "the compiled database was moved away")


class CursorDefaultTests(StageFixture):
    def cursor(self,extra=""):
        # Exercise only the real file-writing block. No package, download, theme renderer or host stage runs.
        source=(ROOT/'automation/57-gnome.sh').read_text()
        block=source[source.index('# The "default" theme'):source.index('mkdir -p /usr/share/cursors/xorg-x11')]
        block=block.replace('/usr/share/icons/',str(self.root)+'/usr/share/icons/')
        harness='set -euo pipefail\ndie(){ printf "%s\\n" "$*" >&2; exit 1; }; mios_ok(){ :; }\nBIBATA_DIR=/usr/share/icons/Bibata-Modern-Classic\n'+extra+'\n'+block
        return subprocess.run(['bash','-c',harness],capture_output=True,text=True,timeout=5,
                              env={'PATH':os.environ['PATH'],'HOME':str(self.root)})

    def test_regular_default_is_installed_and_identical_rerun_keeps_inode(self):
        dest=self.put('usr/share/icons/default/index.theme','[Icon Theme]\nInherits=Adwaita\n')
        result=self.cursor();self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('Inherits=Bibata-Modern-Classic\n',dest.read_text())
        before=dest.stat();result=self.cursor();self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual((dest.stat().st_ino,dest.stat().st_mtime_ns),(before.st_ino,before.st_mtime_ns))
        self.assertEqual(dest.stat().st_mode&0o777,0o644)

    def test_existing_theme_symlink_target_is_not_overwritten(self):
        target=self.put('operator-selected-theme/cursor.theme','operator theme\n');before=target.stat()
        dest=self.path('usr/share/icons/default/index.theme');dest.parent.mkdir(parents=True);dest.symlink_to(target)
        result=self.cursor();self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(target.read_text(),'operator theme\n')
        self.assertEqual((target.stat().st_ino,target.stat().st_mtime_ns),(before.st_ino,before.st_mtime_ns))
        self.assertFalse(dest.is_symlink());self.assertIn('Inherits=Bibata-Modern-Classic\n',dest.read_text())

    def test_linked_default_directory_refuses_without_changing_theme(self):
        target=self.put('operator-selected-theme/index.theme','operator theme\n')
        dest=self.path('usr/share/icons/default');dest.parent.mkdir(parents=True);dest.symlink_to(target.parent,target_is_directory=True)
        result=self.cursor();self.assertNotEqual(result.returncode,0)
        self.assertTrue(dest.is_symlink());self.assertEqual(target.read_text(),'operator theme\n')

    def test_failed_atomic_replace_keeps_old_entry_and_cleans_own_temporary(self):
        dest=self.put('usr/share/icons/default/index.theme','operator theme\n')
        result=self.cursor('mv(){ return 42; }')
        self.assertNotEqual(result.returncode,0);self.assertEqual(dest.read_text(),'operator theme\n')
        self.assertEqual(list(dest.parent.glob('.mios-index.*')),[])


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


RUNNER = ROOT / "automation" / "mios-apply"
LIST = """[build.phases]
list = [
  { ordinal = "10", name = "a", script = "10-a.sh", fatal = true, apply_class = "universal" },
  { ordinal = "20", name = "b", script = "20-b.sh", fatal = true, apply_class = "universal" },
  { ordinal = "25", name = "sshd", script = "25-sshd.sh", fatal = true, apply_class = "universal", access = true },
  { ordinal = "30", name = "c", script = "30-c.sh", fatal = false, apply_class = "universal" },
  { ordinal = "42", name = "n", script = "42-n.sh", native = "chrony", fatal = true, apply_class = "universal", renders = true },
  { ordinal = "55", name = "native-build", script = "55-native-build.sh", fatal = true, apply_class = "universal" },
  { ordinal = "79", name = "boot", script = "79-boot.sh", fatal = true, apply_class = "boot-only" },
  { ordinal = "94", name = "cleanup", script = "94-cleanup.sh", fatal = true, apply_class = "bake-only" },
]
[build.native]
workspaces = ["src"]
[security.fapolicyd_trust]
roots = ["/usr/bin"]
"""


class ApplyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mios-apply-")
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        for directory in ("automation", "usr/share/mios", "etc/ssh"):
            (self.root / directory).mkdir(parents=True)
        (self.root / "usr/share/mios/mios.toml").write_text(LIST)
        (self.root / "etc/ssh/sshd_config").write_text("Port 22\n")
        self.trace = self.root / "trace"
        self.trace.touch()
        self.backups = self.root / "backup"
        for name in ("10-a", "20-b", "25-sshd", "30-c", "55-native-build", "79-boot", "94-cleanup"):
            self.stage(name)

    def stage(self, name, body=""):
        (self.root / "automation" / f"{name}.sh").write_text(
            f'echo "{name} live=$MIOS_LIVE_APPLY" >> "$TRACE"\n{body}\n')

    def entry(self, prefix=""):
        """Private in-process adapter: fixture stages/target only, never a production CLI bypass."""
        script = self.root / "unit-entry.py"
        guard = '''import subprocess
fixture_real_run = subprocess.run
def fixture_run(command, **options):
    if command[0] in ("systemctl", "fapolicyd-cli"):
        return subprocess.CompletedProcess(command, 1)
    return fixture_real_run(command, **options)
subprocess.run = fixture_run
'''
        script.write_text(guard + prefix + f'''
import importlib.machinery, importlib.util, pathlib
loader = importlib.machinery.SourceFileLoader("mios_apply_unit", {str(RUNNER)!r})
module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(module)
module.mutation_target = lambda: pathlib.Path({str(self.root)!r})
raise SystemExit(module.main())
''')
        return script

    def run_apply(self, *args, kind="fhs-host", script=None, **env):
        self.trace.write_text("")
        return subprocess.run(
            ["python3", str(script or self.entry()), *args], capture_output=True, text=True, timeout=60,
            env={"PATH": os.environ["PATH"], "TRACE": str(self.trace), "MIOS_SUBSTRATE": kind,
                 "MIOS_ROOT": str(self.root), "MIOS_VAR_DIR": str(self.root / "var"),
                 "MIOS_APPLY_LOG_DIR": str(self.root / "log"), "MIOS_MIOSD_BIN": "/usr/bin/true",
                 "MIOS_APPLY_BACKUP_DIR": str(self.backups), "GIT_CEILING_DIRECTORIES": str(self.root.parent), **env})

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-C", str(self.root), *args],
                       check=True, capture_output=True)

    def commit(self, name, text=""):
        (self.root / name).parent.mkdir(parents=True, exist_ok=True)
        (self.root / name).write_text(text)
        self.git("add", "-A")
        self.git("commit", "-m", name)

    def ran(self):
        return [line.split()[0] for line in self.trace.read_text().splitlines()]

    def receipt(self):
        return json.loads((self.root / "var/install-stages.json").read_text())["stages"]

    def test_a_failed_stage_does_not_withhold_the_rest(self):
        self.stage("10-a", "echo 'WARN kept the installed build'")
        self.stage("20-b", "echo 'no network'; exit 7")
        self.stage("30-c", "exit 9")
        result = self.run_apply("--apply")
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(self.ran(), ["55-native-build", "10-a", "20-b", "25-sshd", "30-c", "79-boot"])
        self.assertIn("live=1", self.trace.read_text())
        receipt = self.receipt()
        self.assertEqual({s: e["status"] for s, e in receipt.items()},
                         {"10-a.sh": "applied", "20-b.sh": "failed", "25-sshd.sh": "applied", "30-c.sh": "failed",
                          "42-n.sh": "applied", "55-native-build.sh": "applied", "79-boot.sh": "applied",
                          "94-cleanup.sh": "skipped"})
        self.assertEqual((receipt["20-b.sh"]["exit"], receipt["20-b.sh"]["reason"]), (7, "no network"))
        self.assertEqual(receipt["10-a.sh"]["warnings"], ["WARN kept the installed build"])
        self.assertEqual(receipt["94-cleanup.sh"]["reason"], "image build only")

        status = self.run_apply("--status")
        self.assertEqual(status.returncode, 3)
        self.assertRegex(status.stdout, r"failed +20-b\.sh +no network")

        self.stage("20-b")
        self.stage("30-c", "exit 9")  # not required: [build.phases].fatal = false
        self.assertEqual(self.run_apply("--apply", "--resume").returncode, 0)
        self.assertEqual(self.ran(), ["20-b", "30-c"])

    def test_access_files_are_saved_for_root_only(self):
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        saved, = (self.root / "backup").iterdir()
        self.assertEqual(saved.stat().st_mode & 0o777, 0o600)
        listing = subprocess.run(["tar", "-tzf", str(saved)], capture_output=True, text=True).stdout
        self.assertIn("etc/ssh/sshd_config", listing)
        self.assertEqual(self.run_apply("--status").returncode, 0)

    def test_a_checkout_is_not_the_running_system(self):
        """Its stages would change the real /etc/ssh, and its own etc would be saved as the way back."""
        with tempfile.TemporaryDirectory(prefix="mios-apply-live-") as live:
            for setting in ("MIOS_VAR_DIR", "MIOS_APPLY_BACKUP_DIR"):
                for action in (["--apply"], ["--mark-applied", "--stage", "25-sshd"]):
                    refused = self.run_apply(*action, **{setting: live})
                    self.assertEqual((refused.returncode, self.ran()), (2, []), refused.stderr)
                    self.assertIn("not the running system", refused.stderr)
                    self.assertEqual(os.listdir(live), [])
        self.assertFalse((self.root / "backup").exists())
        self.assertEqual(self.run_apply("--apply").returncode, 0)

    def test_backup_restore_and_receipt_name_the_stage_target(self):
        self.backups = self.root / "backup with spaces"
        self.stage("20-b", f'printf "Port 8022\\n" > {shlex.quote(str(self.root / "etc/ssh/sshd_config"))}')
        result = self.run_apply("--apply")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "etc/ssh/sshd_config").read_text(), "Port 8022\n")
        saved = json.loads((self.root / "var/install-stages.json").read_text())
        self.assertEqual((saved["source_root"], saved["target_root"]), (str(self.root), str(self.root)))
        restore = next(line.split("undo with: ", 1)[1] for line in result.stdout.splitlines() if "undo with: " in line)
        command = shlex.split(restore)
        self.assertEqual(command[:3], ["tar", "-C", str(self.root)])
        self.assertEqual(pathlib.Path(command[-1]).parent, self.backups)
        subprocess.run(command, check=True, capture_output=True)
        self.assertEqual((self.root / "etc/ssh/sshd_config").read_text(), "Port 22\n")

    def test_only_named_stages_run_and_an_image_stage_is_refused(self):
        self.assertEqual(self.run_apply("--apply", "--stage", "20-b").returncode, 0)
        self.assertEqual(self.ran(), ["20-b"])
        refused = self.run_apply("--apply", "--stage", "94-cleanup")
        self.assertEqual((refused.returncode, self.ran()), (2, []), refused.stderr)
        self.assertEqual(self.run_apply("--apply", kind="bootc-live").returncode, 2)
        self.assertEqual(self.ran(), [])

    def test_a_moved_head_repeats_no_access_stage(self):
        """HEAD of / moved four times in two hours; each retry would have run the firewall and sshd stages again."""
        self.git("init")
        self.commit("first")
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        self.commit("second")
        self.assertEqual(self.run_apply("--apply", "--resume").returncode, 0)
        self.assertEqual(self.ran(), [])
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        self.assertEqual(self.ran(), ["55-native-build", "10-a", "20-b", "30-c", "79-boot"])
        self.assertEqual(self.run_apply("--apply", "--stage", "25-sshd").returncode, 0)
        self.assertEqual(self.ran(), ["25-sshd"])

    def test_a_machine_older_than_its_receipt_keeps_its_access(self):
        (self.root / "usr/libexec/mios").mkdir(parents=True)
        (self.root / "usr/libexec/mios/miosd").touch()
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        self.assertNotIn("25-sshd", self.ran())
        status = self.run_apply("--status")
        self.assertEqual(status.returncode, 3)
        self.assertRegex(status.stdout, r"unconfirmed +25-sshd\.sh .*--mark-applied")
        self.assertEqual(self.run_apply("--mark-applied", "--stage", "25-sshd").returncode, 0)
        self.assertEqual(self.ran(), [])
        self.assertEqual(self.run_apply("--status").returncode, 0, "everything is applied")

    def test_old_native_programs_write_no_configuration(self):
        """The installed generator was older than the committed compositor configuration and would have undone it."""
        self.git("init")
        self.commit("src/main.rs", "old")
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        self.commit("src/tests/case.rs")
        self.assertEqual(self.run_apply("--status").returncode, 0, "a test does not change the programs")
        self.commit("src/main.rs", "new")
        self.assertRegex(self.run_apply("--status").stdout, r"stale +55-native-build\.sh")
        self.stage("55-native-build", "echo 'this host cannot compile'; exit 1")
        self.assertEqual(self.run_apply("--apply").returncode, 3)
        self.assertIn("10-a", self.ran())
        self.assertEqual({s: e["status"] for s, e in self.receipt().items() if s[:2] in ("42", "55")},
                         {"55-native-build.sh": "failed", "42-n.sh": "held"})
        self.assertEqual(self.run_apply("--apply", "--stage", "42-n").returncode, 3)
        self.stage("55-native-build")
        self.assertEqual(self.run_apply("--apply", "--resume").returncode, 0)
        self.assertEqual(self.ran(), ["55-native-build"])
        self.assertEqual(self.receipt()["42-n.sh"]["status"], "applied")

    def test_the_caller_can_tell_failed_stages_from_a_run_that_did_not_happen(self):
        """A damaged receipt or a failed backup ended with the exit code of a failed stage, and the installer went on."""
        receipt = self.root / "var/install-stages.json"
        receipt.parent.mkdir()
        receipt.write_text("")
        refused = self.run_apply("--apply")
        self.assertEqual((refused.returncode, self.ran()), (2, []))
        self.assertIn("damaged", refused.stderr)
        receipt.unlink()
        (self.root / "backup").touch()
        refused = self.run_apply("--apply")
        self.assertNotIn(refused.returncode, (0, 3))
        self.assertEqual(self.ran(), [])

    def test_a_feature_only_an_image_build_delivers_is_reported_missing(self):
        toml = self.root / "usr/share/mios/mios.toml"
        toml.write_text(toml.read_text().replace('"bake-only" }', '"bake-only", product = "/usr/bin/feature*" }'))
        self.assertEqual(self.run_apply("--apply").returncode, 0)
        status = self.run_apply("--status")
        self.assertEqual(status.returncode, 3)
        self.assertRegex(status.stdout, r"missing +94-cleanup\.sh")
        (self.root / "usr/bin").mkdir()
        (self.root / "usr/bin/feature-1").touch()
        self.assertEqual(self.run_apply("--status").returncode, 0)

    def test_a_new_program_is_trusted_before_the_next_stage(self):
        """Trusted only at the end, a replaced prompt program failed in every shell until then."""
        bin_dir = self.root / "usr/bin"
        bin_dir.mkdir()
        self.stage("10-a", f"touch {bin_dir}/program")
        runner = self.entry(f"""import subprocess
real = subprocess.run
def run(command, **options):
    if command[0] in ("systemctl", "fapolicyd-cli") or "harden" in command:
        if "harden" in command:
            assert command[1:] == ["harden", "--refresh-trust-only"], command
        if command[0] != "systemctl":
            open({str(self.trace)!r}, "a").write("trust\\n")
        return subprocess.CompletedProcess(command, 0)
    return real(command, **options)
subprocess.run = run
""")
        self.run_apply("--apply", "--stage", "10-a", "--stage", "20-b", script=runner)
        self.assertEqual(self.ran()[:4], ["10-a", "trust", "trust", "20-b"])


class TargetBoundaryTests(unittest.TestCase):
    def test_recognition_policy_positive_and_negative_facts(self):
        loader = importlib.machinery.SourceFileLoader("mios_apply_boundary", str(RUNNER))
        module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(module)
        facts = dict(source=pathlib.Path("/"), runner=pathlib.Path("/automation/mios-apply"), uid=0,
                     manager=True, pid1="systemd", top="/", tracked=True, head="a" * 40)
        self.assertEqual(module.target_refusal(**facts), "")
        for key, bad in (("source", pathlib.Path("/checkout")), ("runner", pathlib.Path("/checkout/automation/mios-apply")),
                         ("uid", 1000), ("manager", False), ("pid1", "bash"), ("top", "/parent"),
                         ("tracked", False), ("head", "unknown")):
            with self.subTest(key=key):
                self.assertTrue(module.target_refusal(**{**facts, key: bad}))

    def test_checkout_cli_mutation_refused_before_any_write(self):
        with tempfile.TemporaryDirectory(prefix="mios-target-refusal-") as directory:
            root = pathlib.Path(directory)
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True)
            vendor.write_text(LIST)
            for source in (str(root), "/"):
                for args in (("--apply",), ("--mark-applied", "--stage", "10-a")):
                    env = dict(os.environ, MIOS_ROOT=source, MIOS_SUBSTRATE="fhs-host", MIOS_VAR_DIR=str(root / "state"),
                               MIOS_APPLY_LOG_DIR=str(root / "log"), MIOS_APPLY_BACKUP_DIR=str(root / "backup"))
                    result = subprocess.run(["python3", str(RUNNER), *args], env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("installed /automation/mios-apply", result.stderr)
                    self.assertFalse(any((root / name).exists() for name in ("state", "log", "backup")))

    def test_checkout_inspection_remains_read_only(self):
        with tempfile.TemporaryDirectory(prefix="mios-target-inspect-") as directory:
            root = pathlib.Path(directory)
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True)
            vendor.write_text(LIST)
            env = dict(os.environ, MIOS_ROOT=str(root), MIOS_SUBSTRATE="fhs-host", MIOS_VAR_DIR=str(root / "state"))
            for args in (("--list-stages",), ("--status",)):
                result = subprocess.run(["python3", str(RUNNER), *args], env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0 if args[0] == "--list-stages" else 3, result.stderr)
                self.assertIn("55-native-build.sh", result.stdout)
                self.assertFalse((root / "state").exists())


class SelectionTests(unittest.TestCase):
    """The shipped [build.phases] list and the stage headers."""

    def test_every_header_repeats_the_class_of_its_phase(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as handle:
            phases = tomllib.load(handle)["build"]["phases"]["list"]
        self.assertGreater(len(phases), 70)
        wrong = {}
        for phase in phases:
            script = ROOT / "automation" / phase["script"]
            if phase.get("native"):
                continue
            found = re.search(r"^# MIOS_APPLY_CLASS=(\S+)$", script.read_text(), re.M)
            if not found or found.group(1) != phase["apply_class"]:
                wrong[phase["script"]] = (found and found.group(1), phase["apply_class"])
        self.assertEqual(wrong, {}, "header class, [build.phases] class")

    def test_a_running_machine_never_takes_the_image_cleanup_or_the_source_gates(self):
        out = subprocess.run(["python3", str(RUNNER), "--list-stages"], capture_output=True, text=True,
                             env=dict(os.environ, MIOS_SUBSTRATE="fhs-host", MIOS_ROOT=str(ROOT)), check=True).stdout
        stages = out.split()
        self.assertEqual(stages[0], "55-native-build.sh")
        self.assertIn("42-chrony-render.sh", stages)
        for script in ("01-system-files-overlay.sh", "88-finalize.sh", "91-strip-build-toolchain.sh",
                       "92-export-sbom.sh", "94-cleanup.sh", "97-ssot-lint.sh", "98-drift-checks.sh"):
            self.assertNotIn(script, stages)

    def test_the_stages_that_decide_access_are_marked(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as handle:
            marked = {p["name"] for p in tomllib.load(handle)["build"]["phases"]["list"] if p.get("access")}
        self.assertLessEqual({"user", "accounts-db", "dns-config", "subuid-alloc", "fapolicyd-trust", "firewall-ports",
                              "firewall", "sshd-port", "hardening"}, marked)


if __name__ == "__main__":
    unittest.main()
