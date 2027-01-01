#!/usr/bin/env python3
"""Exercise only mios-pull's extracted trust function, with every command replaced by a private stub."""
from fnmatch import fnmatchcase
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class PullTrustScope(unittest.TestCase):
    def test_refresh_uses_only_the_trust_api_then_official_database_update(self):
        source = (ROOT / "usr/bin/mios-pull").read_text()
        body = re.search(r"^trust_new_programs\(\) \{.*?^\}", source, re.M | re.S).group()
        with tempfile.TemporaryDirectory(prefix="mios-trust-scope-") as tmp:
            root = Path(tmp)
            log = root / "calls"
            for name in ("systemctl", "miosd", "fapolicyd-cli", "mios-unit-presets"):
                stub = root / name
                stub.write_text('#!/bin/bash\nprintf "%s\\n" "' + name + ' $*" >>"$CONTROL_LOG"\n')
                stub.chmod(0o755)
            for name in ("miosd", "mios-unit-presets"):
                body = body.replace("/usr/libexec/mios/" + name, str(root / name))
            fixture = root / "function.sh"
            fixture.write_text('NS=""\nwarn() { printf "%s\\n" "$*" >&2; }\n' + body + "\ntrust_new_programs\n")
            done = subprocess.run([shutil.which("bash"), str(fixture)],
                                  env={"PATH": str(root), "CONTROL_LOG": str(log)},
                                  capture_output=True, text=True, timeout=5)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(log.read_text().splitlines(), [
                "systemctl -q is-active fapolicyd.service",
                "miosd harden --refresh-trust-only",
                "fapolicyd-cli --update",
                "mios-unit-presets --help",
            ])


class BuildFolder(unittest.TestCase):
    def test_only_the_owner_runs_programs_and_only_from_the_build_folder(self):
        ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        folder = ssot["paths"]["build_dir"]
        rules = [r for r in (ROOT / "etc/fapolicyd/fapolicyd.rules").read_text().splitlines() if r and r[0] != "#"]
        mine = f"allow perm=execute uid=1000 : dir={folder}/"
        self.assertEqual([r for r in rules if folder in r], [mine])
        self.assertLess(rules.index(mine), rules.index("deny_audit perm=execute all : all"))
        # Nobody else may write there.
        self.assertIn(f"d {folder} 0755 1000 1000 -\n", (ROOT / "usr/lib/tmpfiles.d/50-mios.conf").read_text())


class AppsRun(unittest.TestCase):
    RULES = ROOT / "etc/fapolicyd/fapolicyd.rules"

    def runs(self, path, uid=1000):
        """What fapolicyd.rules(5) says about a program that fapolicyd does not know."""
        def glob(pattern):
            pairs = list(zip(pattern.split("/"), path.split("/")))
            return pattern.count("/") == path.count("/") and all(
                fnmatchcase(name, part) and (name[:1] != "." or part[:1] == ".") for part, name in pairs)

        for rule in self.RULES.read_text().splitlines():
            if not re.match(r"\w+ perm=(any|execute) ", rule):
                continue
            subject, target = rule.split(" ", 2)[2].split(" : ")
            key, _, value = target.partition("=")
            if subject in ("all", f"uid={uid}") and (
                    target == "all" or (key == "dir" and path.startswith(value)) or (key == "path" and any(
                        glob(v[5:]) if v.startswith("glob:") else v == path for v in value.split(",")))):
                return rule.startswith("allow")

    def test_apps_and_games_run(self):
        for home in ("/home/anna", "/var/home/anna"):
            for program in (".local/share/Steam/steam.sh", ".local/share/Steam/ubuntu12_32/reaper",
                            ".local/share/Steam/steamapps/common/Proton - Experimental/files/bin/wine64",
                            ".local/share/Steam/steamrt64/pv-runtime/r/pressure-vessel/libexec/steam-runtime-tools-0/srt-bwrap",
                            ".local/share/lutris/runners/wine/ge/bin/wine", ".local/share/umu/steamrt3/umu", "Games/doom/doom",
                            ".cache/protontricks/proton/Proton 11.0/bin/wine", "AppImages/app.appimage",
                            ".local/share/mios/blender/blender-5/blender"):
                self.assertTrue(self.runs(f"{home}/{program}"), program)
                self.assertFalse(self.runs(f"{home}/{program}", uid=1001), program)
                self.assertFalse(self.runs(f"{home}/{program}", uid=0), program)
        for program in ("/usr/share/code/code", "/usr/share/cockpit/issue/update-issue"):
            self.assertTrue(self.runs(program, uid=0) and self.runs(program, uid=1001), program)
        self.assertTrue(self.runs("/var/lib/mios/agent-cli/npm/bin/codex"))
        self.assertFalse(self.runs("/var/lib/mios/agent-cli/npm/bin/codex", uid=0))

    def test_hidden_files_and_folders_of_apps_run(self):
        """In a pattern, * skips a name that starts with a dot: ~/AppImages/.x was blocked while ~/AppImages/x ran."""
        folders = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["security"]["fapolicyd_apps"]["folders"]
        for home in ("/home/anna", "/var/home/anna"):
            for folder in folders:
                for program in (".x", ".wine/drive_c/x.exe", "a/b/.x", "a/.b/c/d/x", "a/b/c/d/e/f/g/h/i/j/k/.x"):
                    self.assertTrue(self.runs(f"{home}/{folder}/{program}"), f"{folder}/{program}")
                    self.assertFalse(self.runs(f"{home}/{folder}/{program}", uid=1001), f"{folder}/{program}")
                    self.assertFalse(self.runs(f"{home}/{folder}/{program}", uid=0), f"{folder}/{program}")
        for program in (".x", ".AppImages/x", ".Games/x", ".cache/.x", ".cache/x", ".local/.x", ".local/share/.x", ".local/share/x/.y",
                        ".local/share/.Steam/x", ".ssh/x", "Downloads/.x"):
            self.assertFalse(self.runs(f"/home/anna/{program}"), program)

    def test_everything_else_stays_blocked(self):
        for program in ("/home/anna/Downloads/x", "/home/anna/Desktop/x", "/home/anna/x", "/home/anna/.local/bin/x",
                        "/home/anna/.config/x", "/home/anna/Downloads/AppImages/x", "/tmp/x", "/var/tmp/x", "/run/media/anna/usb/x",
                        "/usr/lib/containers/storage/overlay/0/diff/tmp/x", "/var/lib/mios/ai/x"):
            self.assertFalse(self.runs(program), program)

    def test_no_folder_of_programs_may_start_everything(self):
        """Before the colon stands who starts a program: a folder there lets each program in it start any file."""
        rules = [r for r in self.RULES.read_text().splitlines() if re.match(r"allow perm=(any|execute) ", r)]
        self.assertEqual([r for r in rules if re.search(r"\b(dir|path)=", r.split(" : ")[0])], [])

    def test_scripts_of_services_are_in_the_trust_list(self):
        roots = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["security"]["fapolicyd_trust"]["roots"]
        for script in ("/etc/tuned/profiles/p/hook.sh", "/etc/greenboot/check/required.d/x.sh", "/etc/grub.d/10_linux",
                       "/etc/kernel/install.d/99-x.install", "/etc/smartmontools/smartd_warning.sh",
                       "/usr/lib/systemd/system-sleep/ventulusd", "/usr/local/lib/steam/bin_steam.sh"):
            self.assertTrue(any(script.startswith(root + "/") for root in roots), script)

    @unittest.skipUnless(shutil.which("fapolicyd-cli"), "fapolicyd is not installed")
    def test_fapolicyd_accepts_the_rules(self):
        done = subprocess.run(["fapolicyd-cli", "--check-rules", self.RULES], capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)


class PeopleRunTheirOwnApps(unittest.TestCase):
    """Each enabled person of [users.<name>] with a Linux login runs the [security.fapolicyd_apps] folders of their own
    home only; nobody runs another's, and the vendor tier (no people) renders exactly the owner's rules."""

    def render(self, users):
        import copy
        import importlib.machinery
        import importlib.util
        import uuid
        loader = importlib.machinery.SourceFileLoader(f"render_{uuid.uuid4().hex}", str(ROOT / "usr/libexec/mios/mios-dotfiles-render"))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        module = importlib.util.module_from_spec(spec)
        loader.exec_module(module)
        merged = copy.deepcopy(tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text()))
        merged["users"] = users
        return module._home_app_rules(merged).splitlines(), merged

    def test_each_person_runs_only_their_own_apps(self):
        import uuid
        vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        first, last = vendor["accounts"]["people"]["uids"]
        names = [f"p{uuid.uuid4().hex[:8]}" for _ in range(3)]
        uids = [first, first + 1, last]
        users = {names[0]: {"uid": uids[0], "os": ["linux"]},
                 names[1]: {"uid": uids[1], "os": ["linux"], "enabled": False},
                 names[2]: {"uid": uids[2], "os": []}}
        rules, merged = self.render(users)
        apps = merged["security"]["fapolicyd_apps"]
        mine = [r for r in rules if r.startswith(f"allow perm=execute uid={uids[0]} : ")]
        self.assertEqual(len(mine), len(apps["folders"]))
        for rule in mine:
            globs = rule.partition(" : path=")[2].split(",")
            self.assertTrue(all(any(g.startswith(f"glob:{h}/{names[0]}/") for h in apps["homes"]) for g in globs), rule)
        self.assertFalse([r for r in rules if f"uid={uids[1]} " in r or f"uid={uids[2]} " in r],
                         "a switched-off person or one with no Linux login runs nothing")
        owner, _ = self.render({})
        self.assertEqual([r for r in rules if " uid=1000 " in r], owner)
        self.assertTrue(all(" uid=1000 " in r for r in owner))


if __name__ == "__main__":
    unittest.main(verbosity=2)
