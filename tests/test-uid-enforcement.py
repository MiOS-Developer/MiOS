#!/usr/bin/env python3
# AI-hint: Unit and regression test suite for test-uid-enforcement functionality.
# AI-functions: TestMachineAccounts, TestClaimLogin, TestIdentityGuard, TestRootExtractOwner, TestMiosAccountPrivilege, TestOwnershipByName

"""
The accounts of every MiOS machine: the person's login ([identity].username) has uid 1000, and "mios"
is a system account with a fixed uid.
"""

import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "user")))
import uid_enforce

class TestIdentityGuard(unittest.TestCase):
    """The MiOS login is the vendor/host [identity].username, resolved through one guard, never uid 1000."""

    ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    WINDOWS = os.path.join(ROOT, "usr", "share", "mios", "windows")
    CALLERS = ("mios-native-client-setup.ps1", "mios-claude-mcp-setup.ps1")

    def probe(self, name):
        import re
        with open(os.path.join(self.WINDOWS, name), encoding="utf-8") as fh:
            match = re.search(r"^\s*\$identityProbe = '((?:[^']|'')*)'\s*$", fh.read(), re.M)
        self.assertIsNotNone(match, f"{name} carries no $identityProbe")
        return match.group(1).replace("''", "'")

    def test_no_uid_1000_lookup_in_windows_setups(self):
        for name in sorted(os.listdir(self.WINDOWS)):
            if name.endswith(".ps1"):
                with open(os.path.join(self.WINDOWS, name), encoding="utf-8") as fh:
                    self.assertNotIn("getpwuid(1000)", fh.read(), f"{name} resolves the login by uid")

    def test_one_guard_in_every_caller(self):
        self.assertEqual(len({self.probe(name) for name in self.CALLERS}), 1, "the callers' guards differ")

    @unittest.skipUnless(os.name == "posix", "the guard runs on the Linux builder")
    def test_guard_accepts_only_a_login_account(self):
        import pwd, subprocess, tempfile
        sys.path.insert(0, os.path.join(self.ROOT, "usr", "lib", "mios"))
        import mios_toml
        uid_min = mios_toml._uid_min()
        login = lambda e: e.pw_uid != 0 and e.pw_uid >= uid_min and not e.pw_shell.endswith(("nologin", "false"))
        accounts = pwd.getpwall()
        good = next((e.pw_name for e in accounts if login(e)), None)
        system = next((e.pw_name for e in accounts if 0 < e.pw_uid < uid_min), None)
        nologin = next((e.pw_name for e in accounts if e.pw_uid >= uid_min and not login(e)), None)
        probe = self.probe(self.CALLERS[0])
        with tempfile.TemporaryDirectory() as tmp:
            vendor = os.path.join(tmp, "mios.toml")
            env = dict(os.environ, MIOS_VENDOR_TOML=vendor, MIOS_HOST_TOML=os.path.join(tmp, "absent.toml"),
                       MIOS_VENDOR_TOML_D=os.path.join(tmp, "v.d"), MIOS_HOST_TOML_D=os.path.join(tmp, "h.d"),
                       PYTHONPATH=os.path.join(self.ROOT, "usr", "lib", "mios"))
            for key in ("MIOS_TOML_ROOT", "MIOS_TOML", "MIOS_USER_TOML"):
                env.pop(key, None)
            def run(name):
                with open(vendor, "w", encoding="utf-8") as fh:
                    fh.write(f'[identity]\nusername = "{name}"\n')
                return subprocess.run([sys.executable, "-c", probe], env=env, capture_output=True, text=True)
            for refused in ("root", "", "no-such-mios-account", system, nologin):
                if refused is None:
                    continue
                res = run(refused)
                self.assertEqual(res.returncode, 1, f"{refused!r} must be refused")
                self.assertIn("[identity].username", res.stderr)
                self.assertEqual(res.stdout, "")
            if good is None:
                self.skipTest("this host has no login account to accept")
            res = run(good)
            self.assertEqual((res.returncode, res.stdout.strip()), (0, good), res.stderr)

class TestMachineAccounts(unittest.TestCase):
    ROOT = pathlib.Path(__file__).resolve().parents[1]

    def stage(self, root, login):
        """Run automation/11-user.sh's login block (image branch) with every path under root."""
        source = (self.ROOT / "automation/11-user.sh").read_text()
        block = source.split('mios_log "Creating login', 1)[1].split("\n", 1)[1].split("systemd-sysusers --root=/", 1)[0]
        for path in ("/usr/lib/sysusers.d", "/usr/lib/tmpfiles.d"):
            block = block.replace(f"> {path}", f"> {root}{path}")
        subprocess.run(["bash", "-euc", 'C_USER="$1"\n' + block, "stage", login], check=True)

    def test_every_machine_has_the_login_and_the_system_account(self):
        with tempfile.TemporaryDirectory(prefix="mios-accounts-") as tmp:
            for directory in ("etc", "usr/lib/sysusers.d", "usr/lib/tmpfiles.d"):
                os.makedirs(os.path.join(tmp, directory))
            for conf in (self.ROOT / "usr/lib/sysusers.d").glob("*.conf"):
                pathlib.Path(tmp, "usr/lib/sysusers.d", conf.name).write_text(conf.read_text())
            self.stage(tmp, "user")
            result = subprocess.run(["systemd-sysusers", f"--root={tmp}"], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            users = {row[0]: row for row in (line.split(":") for line in pathlib.Path(tmp, "etc/passwd").read_text().splitlines())}
            groups = {row[0]: row[3].split(",") for row in (line.split(":") for line in pathlib.Path(tmp, "etc/group").read_text().splitlines())}
            self.assertEqual((users["user"][2], users["user"][5], users["user"][6]), ("1000", "/var/home/user", "/bin/bash"))
            self.assertEqual((users["mios"][2], users["mios"][3], users["mios"][6]), ("799", "798", "/usr/sbin/nologin"))
            member = lambda name: {group for group, names in groups.items() if name in names}
            self.assertEqual(member("mios"), {"mios-ai", "mios-sys", "mios-hermes"})
            # Group mios may use the rootful podman socket.
            self.assertEqual(member("user"), {"wheel", "libvirt", "kvm", "video", "render", "input", "dialout", "docker",
                                              "mios", "mios-ai", "mios-sys", "mios-hermes"})
            rows = [line.split() for line in pathlib.Path(tmp, "usr/lib/tmpfiles.d/15-mios-login.conf").read_text().splitlines()]
            self.assertIn(["f", "/var/lib/systemd/linger/user", "0644", "root", "root", "-"], rows)
            self.assertTrue(all(row[3:5] == ["user", "user"] for row in rows if row[1].startswith("/var/home/")), rows)

    def test_the_stage_never_removes_an_account(self):
        source = (self.ROOT / "automation/11-user.sh").read_text()
        for command in ("userdel", "groupdel"):
            self.assertNotIn(command, source)

    def test_the_login_cannot_be_the_system_account(self):
        with tempfile.TemporaryDirectory(prefix="mios-accounts-") as tmp:
            os.symlink(self.ROOT / "usr", os.path.join(tmp, "usr"))
            os.mkdir(os.path.join(tmp, "automation"))
            stage = pathlib.Path(tmp, "automation/11-user.sh")
            stage.write_text((self.ROOT / "automation/11-user.sh").read_text().replace("command -v authselect", "false"))
            result = subprocess.run(["bash", str(stage)], capture_output=True, text=True, timeout=60,
                                    env={"PATH": os.environ["PATH"], "MIOS_IDENTITY_USERNAME": "mios"})
            self.assertEqual(result.returncode, 1, result)
            self.assertIn("system account", result.stdout + result.stderr)

    def test_wsl_opens_terminals_as_the_login(self):
        import tomllib
        with open(self.ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            login = tomllib.load(fh)["identity"]["username"]
        self.assertIn(f"default={login}", (self.ROOT / "etc/wsl.conf").read_text().splitlines())

    def test_no_program_takes_the_system_account_for_the_person(self):
        pattern = re.compile(r"\b(?:id(?: -[a-zA-Z]+)? |getent passwd |usermod -aG \S+ |(?:su|sudo|runuser) (?:- |-u ))mios\b(?![-.])")
        hits = []
        for directory in ("usr/libexec/mios", "usr/bin", "automation"):
            for path in (self.ROOT / directory).iterdir():
                if path.is_file() and not path.is_symlink() and path.name != "manifest.json":
                    text = path.read_text(encoding="utf-8", errors="ignore")
                    hits += [f"{directory}/{path.name}: {match}" for match in pattern.findall(text)]
        self.assertEqual(hits, [])


class TestClaimLogin(unittest.TestCase):
    """A plain Fedora installation has a uid-1000 login under another name: it becomes the MiOS login."""

    def machine(self, tmp, *accounts):
        root = pathlib.Path(tmp)
        for directory in ("etc", "home/alice", "var/lib/systemd/linger"):
            (root / directory).mkdir(parents=True)
        (root / "var/lib/systemd/linger/alice").write_text("")
        (root / "etc/passwd").write_text("root:x:0:0:root:/root:/bin/bash\n" + "".join(f"{row}\n" for row in accounts))
        (root / "etc/shadow").write_text("root:!:1::::::\nalice:$6$hash:20000:0:99999:7:::\n")
        (root / "etc/group").write_text("root:x:0:\nwheel:x:10:bob,alice\nalice:x:1000:\n")
        (root / "etc/gshadow").write_text("wheel:::bob,alice\nalice:!::\n")
        (root / "etc/subuid").write_text("alice:524288:65536\n")
        (root / "etc/shadow").chmod(0o600)
        return root

    def claim(self, root, login="user"):
        return subprocess.run([sys.executable, uid_enforce.__file__, login, "--root", str(root)], capture_output=True, text=True)

    def test_the_login_takes_the_name_and_keeps_everything_else(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.machine(tmp, "alice:x:1000:1000:Alice:/home/alice:/bin/zsh", "bob:x:1001:1001::/home/bob:/bin/bash")
            result = self.claim(root)
            self.assertEqual(result.returncode, 0, result.stderr)
            read = lambda name: (root / "etc" / name).read_text().splitlines()
            self.assertIn("user:x:1000:1000:Alice:/home/alice:/bin/zsh", read("passwd"))
            self.assertIn("bob:x:1001:1001::/home/bob:/bin/bash", read("passwd"))
            self.assertIn("user:$6$hash:20000:0:99999:7:::", read("shadow"))
            self.assertEqual(read("group"), ["root:x:0:", "wheel:x:10:bob,user", "user:x:1000:"])
            self.assertEqual(read("gshadow"), ["wheel:::bob,user", "user:!::"])
            self.assertEqual(read("subuid"), ["user:524288:65536"])
            self.assertEqual((root / "etc/shadow").stat().st_mode & 0o777, 0o600)
            self.assertEqual(os.readlink(root / "home/user"), "/home/alice")
            self.assertEqual(os.listdir(root / "var/lib/systemd/linger"), ["user"])
            before = (root / "etc/passwd").read_bytes()
            self.assertEqual(self.claim(root).returncode, 0)
            self.assertEqual((root / "etc/passwd").read_bytes(), before)

    def test_nothing_changes_when_the_name_is_taken_or_reserved(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.machine(tmp, "alice:x:1000:1000::/home/alice:/bin/bash", "user:x:1002:1002::/home/user:/bin/bash")
            before = (root / "etc/passwd").read_bytes()
            for login, reason in (("user", "already exists"), ("mios", "belongs to the system"), ("root", "belongs to the system"), ("a b", "not a login name")):
                result = self.claim(root, login)
                self.assertEqual(result.returncode, 1, login)
                self.assertIn(reason, result.stderr)
            self.assertEqual((root / "etc/passwd").read_bytes(), before)

    def test_a_machine_without_a_login_is_left_to_the_user_stage(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.machine(tmp)
            before = (root / "etc/passwd").read_bytes()
            self.assertEqual(self.claim(root).returncode, 0)
            self.assertEqual((root / "etc/passwd").read_bytes(), before)

class TestRootExtractOwner(unittest.TestCase):
    """A tar extract that runs as root never keeps the archive's numeric owner (uid 1000) on a system path."""

    ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    # The Bibata cursor extracts into /usr/share/icons; upstream ships its files as uid 1000.
    SITES = {"automation/57-gnome.sh": 1, "usr/libexec/mios/mios-cursor-ensure": 1}

    def extracts(self, rel):
        import re
        import shlex
        with open(os.path.join(self.ROOT, rel), encoding="utf-8") as fh:
            for line in fh:
                code = line.split(" #", 1)[0]
                if code.lstrip().startswith("#"):
                    continue
                for match in re.finditer(r"\btar\s+([^;|&]*)", code):
                    words = shlex.split(match.group(1))
                    if "--extract" in words or any(re.fullmatch(r"-[A-Za-z]*x[A-Za-z]*", w) for w in words):
                        yield words

    def test_root_extracts_drop_the_archive_owner(self):
        for rel, count in self.SITES.items():
            commands = list(self.extracts(rel))
            self.assertEqual(len(commands), count, f"{rel}: expected {count} tar extracts, found {commands}")
            for words in commands:
                self.assertIn("--no-same-owner", words, f"{rel}: tar {' '.join(words)} keeps the archive owner as root")

    @unittest.skipUnless(hasattr(os, "geteuid") and os.geteuid() == 0, "tar keeps the archive owner only when run as root")
    def test_no_same_owner_is_what_drops_uid_1000(self):
        import io
        import subprocess
        import tarfile
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            archive = os.path.join(tmp, "theme.tar")
            with tarfile.open(archive, "w") as tar:
                for name, kind in (("Theme", tarfile.DIRTYPE), ("Theme/cursors", tarfile.DIRTYPE), ("Theme/cursors/left_ptr", tarfile.REGTYPE)):
                    info = tarfile.TarInfo(name)
                    info.type, info.uid, info.gid, info.mode = kind, 1000, 1000, 0o755
                    tar.addfile(info, io.BytesIO(b"") if kind == tarfile.REGTYPE else None)
            for i, (flags, owner) in enumerate((([], 1000), (["--no-same-owner"], 0))):
                dest = os.path.join(tmp, f"dest{i}")
                os.mkdir(dest)
                subprocess.run(["tar", "-xf", archive, "-C", dest, *flags], check=True)
                for sub in ("Theme", "Theme/cursors", "Theme/cursors/left_ptr"):
                    self.assertEqual(os.stat(os.path.join(dest, sub)).st_uid, owner, f"tar {flags}: {sub}")

class TestMiosAccountPrivilege(unittest.TestCase):
    """The mios service account has no root: no sudoers rule and no wheel membership. The SSOT login keeps its own
    grant (00-mios-dev, and the wheel membership 11-user.sh renders for it), and the agent's grant is its own file."""

    ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

    def sudoers_rules(self):
        for rel in (os.path.join("etc", "sudoers.d"), os.path.join("usr", "lib", "sudoers.d")):
            directory = os.path.join(self.ROOT, rel)
            for name in sorted(os.listdir(directory)):
                with open(os.path.join(directory, name), encoding="utf-8") as fh:
                    for number, line in enumerate(fh, 1):
                        text = line.strip()
                        if text and not text.startswith(("#", "Defaults", "Cmnd_Alias")):
                            yield f"{rel}/{name}:{number}", text.split()[0], text

    def sysusers_directives(self):
        directory = os.path.join(self.ROOT, "usr", "lib", "sysusers.d")
        for name in sorted(os.listdir(directory)):
            if name.endswith(".conf"):
                with open(os.path.join(directory, name), encoding="utf-8") as fh:
                    for number, line in enumerate(fh, 1):
                        text = line.strip()
                        if text and not text.startswith("#"):
                            yield f"{name}:{number}", " ".join(text.split())

    def test_mios_has_no_sudoers_rule(self):
        hits = [where for where, who, _ in self.sudoers_rules() if who == "mios"]
        self.assertEqual(hits, [], "the mios service account must not have a sudoers rule")

    def test_mios_is_not_in_wheel(self):
        hits = [where for where, text in self.sysusers_directives() if text.split()[:3] == ["m", "mios", "wheel"]]
        self.assertEqual(hits, [], "the mios service account must not be a wheel member")

    def test_sysusers_directives_are_declared_once(self):
        first, repeats = {}, []
        for where, text in self.sysusers_directives():
            if text in first:
                repeats.append(f"{where} repeats {first[text]}: {text}")
            else:
                first[text] = where
        self.assertEqual(repeats, [])

    def test_login_keeps_its_grant_and_wheel(self):
        self.assertIn(("user", "user ALL=(ALL) NOPASSWD: ALL"), [(who, text) for _, who, text in self.sudoers_rules()])
        with open(os.path.join(self.ROOT, "automation", "11-user.sh"), encoding="utf-8") as fh:
            self.assertIn("m ${C_USER} wheel", fh.read())

    def test_agent_grant_is_its_own_and_unchanged(self):
        with open(os.path.join(self.ROOT, "etc", "sudoers.d", "10-mios-hermes"), encoding="utf-8") as fh:
            lines = [line.strip() for line in fh if line.strip() and not line.strip().startswith("#")]
        self.assertEqual(lines, ["Defaults:mios-hermes !requiretty", "mios-hermes ALL=(ALL) NOPASSWD: ALL",
                                 "Defaults:mios-ai !requiretty", "mios-ai ALL=(ALL) NOPASSWD: ALL"])


class TestOwnershipByName(unittest.TestCase):
    ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

    def test_bibata_tree_is_refused_unless_root_owned(self):
        # TestRootExtractOwner pins --no-same-owner on the extract; this is the build's own check of the result.
        with open(os.path.join(self.ROOT, "automation", "57-gnome.sh"), encoding="utf-8") as fh:
            script = fh.read()
        guard = 'find "$BIBATA_DIR" \\( ! -uid 0 -o ! -gid 0 \\) -print -quit'
        self.assertIn(guard, script, "the build must refuse a Bibata tree that is not root:root")
        last_extract = script.rfind("tar -xf")
        installed = script.find('mios_ok "Bibata cursor installed')
        self.assertTrue(last_extract < script.find(guard) < installed,
                        "the root:root check must run after the extract and before the install is reported")

if __name__ == "__main__":
    unittest.main()
